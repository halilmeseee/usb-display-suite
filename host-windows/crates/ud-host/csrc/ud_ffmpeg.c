/*
 * ud_ffmpeg.c — thin FFmpeg wrapper for ud-host.
 *
 * The Rust side only sees the small API below, so no bindgen/libclang is
 * needed to build the host: just FFmpeg's headers and import libraries.
 *
 * Video:
 *   - QSV  : hevc_qsv, zero-copy. The QSV frame pool lives on the *same*
 *            ID3D11Device (Intel iGPU) as the capture; each frame is mapped
 *            to its D3D11 texture and the caller copies NV12 into it.
 *   - NVENC: hevc_nvenc fed with system-memory NV12 frames. No D3D11 device
 *            is ever created on the NVIDIA GPU by us.
 *   - AMF  : hevc_amf (AMD), system-memory NV12 frames.
 *   - x264 : libx264 (H.264, software), system-memory NV12 frames. Last resort
 *            when no hardware HEVC encoder works; the client must accept h264.
 * Audio:
 *   - libopus, 48 kHz, float interleaved, low-delay.
 */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11.h>

#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavutil/avutil.h>
#include <libavutil/channel_layout.h>
#include <libavutil/error.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libavutil/log.h>
#include <libavutil/opt.h>

#define UD_BACKEND_QSV 0
#define UD_BACKEND_NVENC 1
#define UD_BACKEND_AMF 2
#define UD_BACKEND_X264 3

static const char *backend_name(int backend)
{
    switch (backend) {
    case UD_BACKEND_QSV: return "hevc_qsv";
    case UD_BACKEND_NVENC: return "hevc_nvenc";
    case UD_BACKEND_AMF: return "hevc_amf";
    case UD_BACKEND_X264: return "libx264";
    default: return NULL;
    }
}

/* hwcontext_qsv.h needs the oneVPL headers, which FFmpeg's dev packages do
 * not ship. Only the stable prefix of AVQSVFramesContext is needed here. */
typedef struct UdQsvFramesPrefix {
    void *surfaces;
    int nb_surfaces;
    int frame_type;
} UdQsvFramesPrefix;
#define UD_MFX_MEMTYPE_VIDEO_MEMORY_DECODER_TARGET 0x0010
#define UD_MFX_MEMTYPE_VIDEO_MEMORY_ENCODER_TARGET 0x1000

typedef struct UdPacket {
    const uint8_t *data;
    int size;
    int64_t pts;
    int keyframe;
} UdPacket;

typedef struct UdVideoEncoder {
    int backend;
    AVCodecContext *ctx;
    AVBufferRef *d3d_device;
    AVBufferRef *qsv_device;
    AVBufferRef *frames;
    AVFrame *frame;  /* QSV: pool frame being filled; NVENC: reusable NV12 frame */
    AVFrame *mapped; /* QSV: D3D11 view of `frame` while it is written */
    AVPacket *pkt;
    int frame_pending;
} UdVideoEncoder;

typedef struct UdAudioEncoder {
    AVCodecContext *ctx;
    AVFrame *frame;
    AVPacket *pkt;
    int channels;
} UdAudioEncoder;

static void set_err(char *err, int errlen, const char *what, int code)
{
    char buf[AV_ERROR_MAX_STRING_SIZE] = {0};
    if (!err || errlen <= 0)
        return;
    if (code)
        av_strerror(code, buf, sizeof buf);
    snprintf(err, (size_t)errlen, "%s%s%s", what, code ? ": " : "", code ? buf : "");
}

void ud_ff_init(int verbose)
{
    av_log_set_level(verbose ? AV_LOG_VERBOSE : AV_LOG_WARNING);
}

const char *ud_ff_version(void)
{
    return av_version_info();
}

void ud_ff_strerror(int code, char *buf, int len)
{
    av_strerror(code, buf, (size_t)len);
}

int ud_venc_available(int backend)
{
    const char *name = backend_name(backend);
    return name && avcodec_find_encoder_by_name(name) != NULL;
}

/* ------------------------------------------------------------------------ */
/* Video                                                                    */
/* ------------------------------------------------------------------------ */

void ud_venc_close(UdVideoEncoder *e)
{
    if (!e)
        return;
    av_frame_free(&e->mapped);
    av_frame_free(&e->frame);
    av_packet_free(&e->pkt);
    avcodec_free_context(&e->ctx);
    av_buffer_unref(&e->frames);
    av_buffer_unref(&e->qsv_device);
    av_buffer_unref(&e->d3d_device);
    av_free(e);
}

static int setup_qsv_frames(UdVideoEncoder *e, ID3D11Device *device, int w, int h, char *err, int errlen)
{
    AVHWDeviceContext *dc;
    AVD3D11VADeviceContext *d3d;
    AVHWFramesContext *fc;
    int ret;

    e->d3d_device = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA);
    if (!e->d3d_device) {
        set_err(err, errlen, "av_hwdevice_ctx_alloc(D3D11VA)", AVERROR(ENOMEM));
        return AVERROR(ENOMEM);
    }
    dc = (AVHWDeviceContext *)e->d3d_device->data;
    d3d = (AVD3D11VADeviceContext *)dc->hwctx;
    ID3D11Device_AddRef(device); /* FFmpeg releases it on uninit */
    d3d->device = device;
    if ((ret = av_hwdevice_ctx_init(e->d3d_device)) < 0) {
        set_err(err, errlen, "av_hwdevice_ctx_init(D3D11VA)", ret);
        return ret;
    }
    /* QSV session on the same Intel adapter/device as the capture. */
    if ((ret = av_hwdevice_ctx_create_derived(&e->qsv_device, AV_HWDEVICE_TYPE_QSV, e->d3d_device, 0)) < 0) {
        set_err(err, errlen, "derive QSV device from D3D11 (Intel driver / oneVPL runtime missing?)", ret);
        return ret;
    }
    e->frames = av_hwframe_ctx_alloc(e->qsv_device);
    if (!e->frames) {
        set_err(err, errlen, "av_hwframe_ctx_alloc(QSV)", AVERROR(ENOMEM));
        return AVERROR(ENOMEM);
    }
    fc = (AVHWFramesContext *)e->frames->data;
    fc->format = AV_PIX_FMT_QSV;
    fc->sw_format = AV_PIX_FMT_NV12;
    fc->width = w;
    fc->height = h;
    fc->initial_pool_size = 8;
    /* -> D3D11_BIND_DECODER | D3D11_BIND_VIDEO_ENCODER texture array; filled with CopySubresourceRegion. */
    ((UdQsvFramesPrefix *)fc->hwctx)->frame_type =
        UD_MFX_MEMTYPE_VIDEO_MEMORY_DECODER_TARGET | UD_MFX_MEMTYPE_VIDEO_MEMORY_ENCODER_TARGET;
    if ((ret = av_hwframe_ctx_init(e->frames)) < 0) {
        set_err(err, errlen, "av_hwframe_ctx_init(QSV)", ret);
        return ret;
    }
    return 0;
}

static int open_codec(UdVideoEncoder *e, int w, int h, int fps, int kbps, int low_power, char *err, int errlen)
{
    const char *name = backend_name(e->backend);
    const AVCodec *codec = name ? avcodec_find_encoder_by_name(name) : NULL;
    AVCodecContext *c;
    AVDictionary *opts = NULL;
    int ret;

    if (!codec) {
        snprintf(err, (size_t)errlen, "this FFmpeg build has no %s encoder", name ? name : "?");
        return AVERROR_ENCODER_NOT_FOUND;
    }
    avcodec_free_context(&e->ctx);
    c = e->ctx = avcodec_alloc_context3(codec);
    if (!c) {
        set_err(err, errlen, "avcodec_alloc_context3", AVERROR(ENOMEM));
        return AVERROR(ENOMEM);
    }

    c->width = w;
    c->height = h;
    c->time_base = (AVRational){1, 1000000}; /* pts = timestamp_us */
    c->framerate = (AVRational){fps, 1};
    c->bit_rate = (int64_t)kbps * 1000;
    c->rc_max_rate = c->bit_rate;
    /* ~167 ms of VBV. With only ~4 frames (old value) a forced mid-stream IDR of a busy
     * 2800x1752 desktop does not fit; the QSV BRC then skips the frame and FFmpeg fails
     * with "Invalid FrameType:0" (AVERROR_INVALIDDATA), which used to end the session on
     * every keyframe request. Reproduced with ffmpeg.exe: 3.1 Mbit fails, >= 4.7 Mbit passes.
     * Now: 100 ms of VBV (tighter burst cap during heavy motion, smaller send-queue spikes),
     * floored at 1 bit/pixel so a full-screen IDR still fits (2800x1752 -> 4.9 Mbit). */
    {
        int64_t vbv = c->bit_rate / 10;
        int64_t idr_floor = (int64_t)w * h;
        c->rc_buffer_size = (int)(vbv > idr_floor ? vbv : idr_floor);
    }
    c->gop_size = fps * 10;                           /* IDR on demand (request_keyframe) */
    c->max_b_frames = 0;                              /* PROTOCOL §3.1: no B-frames */
    c->color_range = AVCOL_RANGE_MPEG;
    c->colorspace = AVCOL_SPC_BT709;
    c->color_primaries = AVCOL_PRI_BT709;
    c->color_trc = AVCOL_TRC_BT709;
    if (e->backend != UD_BACKEND_X264) {
#ifdef AV_PROFILE_HEVC_MAIN
        c->profile = AV_PROFILE_HEVC_MAIN;
#else
        c->profile = FF_PROFILE_HEVC_MAIN;
#endif
    }
    /* No AV_CODEC_FLAG_GLOBAL_HEADER: VPS/SPS/PPS stay in-band on every IDR. */

    if (e->backend == UD_BACKEND_QSV) {
        c->pix_fmt = AV_PIX_FMT_QSV;
        c->hw_frames_ctx = av_buffer_ref(e->frames);
        av_dict_set(&opts, "preset", "veryfast", 0);
        av_dict_set(&opts, "async_depth", "1", 0);
        av_dict_set(&opts, "low_power", low_power ? "1" : "0", 0);
        av_dict_set(&opts, "forced_idr", "1", 0);
        av_dict_set(&opts, "scenario", "remotegaming", 0);
        av_dict_set(&opts, "adaptive_i", "0", 0);
        av_dict_set(&opts, "adaptive_b", "0", 0);
    } else if (e->backend == UD_BACKEND_AMF) {
        /* Unknown keys stay in `opts` and are ignored by avcodec_open2 (older AMF builds). */
        c->pix_fmt = AV_PIX_FMT_NV12;
        av_dict_set(&opts, "usage", "ultralowlatency", 0);
        av_dict_set(&opts, "quality", "speed", 0);
        av_dict_set(&opts, "rc", "cbr", 0);
        av_dict_set(&opts, "header_insertion_mode", "idr", 0);
        av_dict_set(&opts, "forced_idr", "1", 0);
    } else if (e->backend == UD_BACKEND_X264) {
        c->pix_fmt = AV_PIX_FMT_NV12;
        av_dict_set(&opts, "preset", "ultrafast", 0);
        av_dict_set(&opts, "tune", "zerolatency", 0);
        av_dict_set(&opts, "forced-idr", "1", 0);
        /* SPS/PPS repeated on every IDR (PROTOCOL §3.1); no scene-cut I-frames. */
        av_dict_set(&opts, "x264-params", "repeat-headers=1:scenecut=0", 0);
    } else {
        c->pix_fmt = AV_PIX_FMT_NV12;
        av_dict_set(&opts, "preset", "p1", 0);
        av_dict_set(&opts, "tune", "ull", 0);
        av_dict_set(&opts, "zerolatency", "1", 0);
        av_dict_set(&opts, "rc", "cbr", 0);
        av_dict_set(&opts, "delay", "0", 0);
        av_dict_set(&opts, "rc-lookahead", "0", 0);
        av_dict_set(&opts, "forced-idr", "1", 0);
        av_dict_set(&opts, "no-scenecut", "1", 0);
    }

    ret = avcodec_open2(c, codec, &opts);
    av_dict_free(&opts);
    if (ret < 0) {
        char what[64];
        snprintf(what, sizeof what, "avcodec_open2(%s)", name);
        set_err(err, errlen, what, ret);
    }
    return ret;
}

int ud_venc_open(int backend, void *d3d11_device, int w, int h, int fps, int kbps,
                 UdVideoEncoder **out, char *err, int errlen)
{
    UdVideoEncoder *e;
    int ret;

    *out = NULL;
    if (err && errlen > 0)
        err[0] = 0;
    if (w <= 0 || h <= 0 || fps <= 0 || kbps <= 0) {
        set_err(err, errlen, "invalid encoder parameters", AVERROR(EINVAL));
        return AVERROR(EINVAL);
    }
    e = av_mallocz(sizeof *e);
    if (!e) {
        set_err(err, errlen, "av_mallocz", AVERROR(ENOMEM));
        return AVERROR(ENOMEM);
    }
    e->backend = backend;
    e->pkt = av_packet_alloc();
    e->frame = av_frame_alloc();
    e->mapped = av_frame_alloc();
    if (!e->pkt || !e->frame || !e->mapped) {
        ret = AVERROR(ENOMEM);
        set_err(err, errlen, "alloc", ret);
        goto fail;
    }

    if (backend == UD_BACKEND_QSV) {
        if (!d3d11_device) {
            ret = AVERROR(EINVAL);
            set_err(err, errlen, "QSV needs the capture ID3D11Device", ret);
            goto fail;
        }
        if ((ret = setup_qsv_frames(e, (ID3D11Device *)d3d11_device, w, h, err, errlen)) < 0)
            goto fail;
        /* VDEnc (low_power) is the fastest path on Gen12+; fall back to VME. */
        ret = open_codec(e, w, h, fps, kbps, 1, err, errlen);
        if (ret < 0)
            ret = open_codec(e, w, h, fps, kbps, 0, err, errlen);
        if (ret < 0)
            goto fail;
    } else if (backend == UD_BACKEND_NVENC || backend == UD_BACKEND_AMF || backend == UD_BACKEND_X264) {
        if ((ret = open_codec(e, w, h, fps, kbps, 0, err, errlen)) < 0)
            goto fail;
        e->frame->format = AV_PIX_FMT_NV12;
        e->frame->width = w;
        e->frame->height = h;
        if ((ret = av_frame_get_buffer(e->frame, 0)) < 0) {
            set_err(err, errlen, "av_frame_get_buffer(NV12)", ret);
            goto fail;
        }
    } else {
        ret = AVERROR(EINVAL);
        set_err(err, errlen, "unknown backend", ret);
        goto fail;
    }
    *out = e;
    return 0;

fail:
    ud_venc_close(e);
    return ret;
}

/* QSV: returns the D3D11 texture + array slice backing the next input frame. */
int ud_venc_qsv_begin_frame(UdVideoEncoder *e, void **texture, int *subresource)
{
    int ret;
    if (e->backend != UD_BACKEND_QSV)
        return AVERROR(EINVAL);
    av_frame_unref(e->mapped);
    av_frame_unref(e->frame);
    if ((ret = av_hwframe_get_buffer(e->frames, e->frame, 0)) < 0)
        return ret;
    e->mapped->format = AV_PIX_FMT_D3D11;
    if ((ret = av_hwframe_map(e->mapped, e->frame, AV_HWFRAME_MAP_WRITE | AV_HWFRAME_MAP_OVERWRITE)) < 0) {
        av_frame_unref(e->frame);
        return ret;
    }
    *texture = e->mapped->data[0];
    *subresource = (int)(intptr_t)e->mapped->data[1];
    e->frame_pending = 1;
    return 0;
}

/* NVENC / AMF / x264: returns writable NV12 planes in system memory. */
int ud_venc_sw_begin_frame(UdVideoEncoder *e, uint8_t **y, int *y_stride, uint8_t **uv, int *uv_stride)
{
    int ret;
    if (e->backend == UD_BACKEND_QSV)
        return AVERROR(EINVAL);
    if ((ret = av_frame_make_writable(e->frame)) < 0)
        return ret;
    *y = e->frame->data[0];
    *y_stride = e->frame->linesize[0];
    *uv = e->frame->data[1];
    *uv_stride = e->frame->linesize[1];
    e->frame_pending = 1;
    return 0;
}

int ud_venc_submit(UdVideoEncoder *e, int64_t pts_us, int force_idr)
{
    int ret;
    if (!e->frame_pending)
        return AVERROR(EINVAL);
    e->frame_pending = 0;
    av_frame_unref(e->mapped); /* QSV: end the D3D11 write mapping */
    e->frame->pts = pts_us;
    e->frame->pict_type = force_idr ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
    ret = avcodec_send_frame(e->ctx, e->frame);
    if (e->backend == UD_BACKEND_QSV)
        av_frame_unref(e->frame); /* the encoder holds its own reference */
    return ret;
}

/* 0 = packet returned (valid until the next call), 1 = needs more input, <0 = error. */
int ud_venc_receive(UdVideoEncoder *e, UdPacket *out)
{
    int ret;
    av_packet_unref(e->pkt);
    ret = avcodec_receive_packet(e->ctx, e->pkt);
    if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF)
        return 1;
    if (ret < 0)
        return ret;
    out->data = e->pkt->data;
    out->size = e->pkt->size;
    out->pts = e->pkt->pts;
    out->keyframe = (e->pkt->flags & AV_PKT_FLAG_KEY) != 0;
    return 0;
}

/* ------------------------------------------------------------------------ */
/* Audio (Opus)                                                             */
/* ------------------------------------------------------------------------ */

void ud_aenc_close(UdAudioEncoder *e)
{
    if (!e)
        return;
    av_frame_free(&e->frame);
    av_packet_free(&e->pkt);
    avcodec_free_context(&e->ctx);
    av_free(e);
}

int ud_aenc_open(int sample_rate, int channels, int bitrate, int frame_ms,
                 UdAudioEncoder **out, int *frame_size, char *err, int errlen)
{
    const AVCodec *codec = avcodec_find_encoder_by_name("libopus");
    UdAudioEncoder *e;
    AVDictionary *opts = NULL;
    char dur[16];
    int ret;

    *out = NULL;
    if (err && errlen > 0)
        err[0] = 0;
    if (!codec) {
        snprintf(err, (size_t)errlen, "this FFmpeg build has no libopus encoder");
        return AVERROR_ENCODER_NOT_FOUND;
    }
    e = av_mallocz(sizeof *e);
    if (!e)
        return AVERROR(ENOMEM);
    e->channels = channels;
    e->ctx = avcodec_alloc_context3(codec);
    e->frame = av_frame_alloc();
    e->pkt = av_packet_alloc();
    if (!e->ctx || !e->frame || !e->pkt) {
        ret = AVERROR(ENOMEM);
        set_err(err, errlen, "alloc", ret);
        goto fail;
    }
    e->ctx->sample_rate = sample_rate;
    av_channel_layout_default(&e->ctx->ch_layout, channels);
    e->ctx->sample_fmt = AV_SAMPLE_FMT_FLT;
    e->ctx->bit_rate = bitrate;
    e->ctx->time_base = (AVRational){1, sample_rate};
    snprintf(dur, sizeof dur, "%d", frame_ms);
    av_dict_set(&opts, "application", "lowdelay", 0);
    av_dict_set(&opts, "frame_duration", dur, 0);
    ret = avcodec_open2(e->ctx, codec, &opts);
    av_dict_free(&opts);
    if (ret < 0) {
        set_err(err, errlen, "avcodec_open2(libopus)", ret);
        goto fail;
    }
    e->frame->nb_samples = e->ctx->frame_size;
    e->frame->format = AV_SAMPLE_FMT_FLT;
    e->frame->sample_rate = sample_rate;
    if ((ret = av_channel_layout_copy(&e->frame->ch_layout, &e->ctx->ch_layout)) < 0 ||
        (ret = av_frame_get_buffer(e->frame, 0)) < 0) {
        set_err(err, errlen, "audio frame alloc", ret);
        goto fail;
    }
    *frame_size = e->ctx->frame_size;
    *out = e;
    return 0;

fail:
    ud_aenc_close(e);
    return ret;
}

int ud_aenc_submit(UdAudioEncoder *e, const float *interleaved, int nb_samples, int64_t pts)
{
    int ret;
    if (nb_samples != e->frame->nb_samples)
        return AVERROR(EINVAL);
    if ((ret = av_frame_make_writable(e->frame)) < 0)
        return ret;
    memcpy(e->frame->data[0], interleaved, (size_t)nb_samples * (size_t)e->channels * sizeof(float));
    e->frame->pts = pts;
    return avcodec_send_frame(e->ctx, e->frame);
}

int ud_aenc_receive(UdAudioEncoder *e, UdPacket *out)
{
    int ret;
    av_packet_unref(e->pkt);
    ret = avcodec_receive_packet(e->ctx, e->pkt);
    if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF)
        return 1;
    if (ret < 0)
        return ret;
    out->data = e->pkt->data;
    out->size = e->pkt->size;
    out->pts = e->pkt->pts;
    out->keyframe = 0;
    return 0;
}
