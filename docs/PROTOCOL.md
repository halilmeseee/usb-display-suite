# USB Display Suite — Kablo Protokolü (v1)

Bu belge, Windows host (`host-windows/`) ile Android alıcı (`client-android/`) arasındaki
haberleşme sözleşmesidir. İki taraf da **yalnızca** bu belgeye göre uygulanır; belirsizlik
olursa bu belge güncellenir, kod değil.

- Protokol sürümü: **1**
- Tüm çok baytlı tamsayılar: **Big-Endian (network byte order)**
- Metin: **UTF-8**

---

## 1. Taşıma Katmanı

| Özellik | Değer |
|---|---|
| Taşıma | Tek bir TCP bağlantısı, USB üzerinden ADB port forwarding |
| Port | **`27183`** (her iki uçta) |
| ADB komutu (host çalıştırır) | `adb forward tcp:27183 tcp:27183` |
| TCP sunucusu (listen) | **Android** — `127.0.0.1:27183` üzerinde dinler |
| TCP istemcisi (connect) | **Windows host** — `127.0.0.1:27183` adresine bağlanır |
| Soket seçenekleri | Her iki uçta `TCP_NODELAY = 1` (Nagle kapalı) |

> **Not — rol isimleri:** Bu belgede "istemci" = Android uygulaması (görüntüyü alan taraf),
> "host" = Windows (görüntüyü üreten taraf). TCP seviyesinde ise ADB forward yönü gereği
> Android dinler, host bağlanır.

> **ADB forward tuzağı:** Android tarafında dinleyen soket yokken bile `adb forward`
> bağlantıyı kabul eder ve hemen kapatır. Bu nedenle host, `connect()` başarılı olsa bile
> bağlantıyı ancak geçerli bir `HELLO` (bkz. §4) aldığında "kurulmuş" sayar. EOF veya zaman
> aşımında 500 ms bekleyip yeniden dener.

Video, ses, kontrol ve girdi paketlerinin tamamı aynı TCP akışında, aşağıdaki çerçeve
yapısıyla çoğullanır (multiplex).

---

## 2. Paket Çerçevesi

Her paket = **16 baytlık sabit başlık** + **`payload_len` bayt payload**.
Paketler arasında dolgu (padding) yoktur.

### 2.1 Başlık Düzeni (16 bayt, Big-Endian)

```
 Offset  Boyut  Alan           Tip    Açıklama
 ------  -----  -------------  -----  ------------------------------------------
   0      1     magic[0]       u8     0x55 ('U')
   1      1     magic[1]       u8     0x44 ('D')
   2      1     packet_type    u8     Bkz. §2.2
   3      1     flags          u8     Bkz. §2.3
   4      8     timestamp_us   u64    Mikrosaniye zaman damgası (bkz. §2.4)
  12      4     payload_len    u32    Başlıktan sonra gelen payload bayt sayısı
 ------  -----
  Toplam: 16 bayt
```

```
  0       1       2       3       4                               12              16
  +-------+-------+-------+-------+-------------------------------+---------------+
  | 0x55  | 0x44  | type  | flags |   timestamp_us (u64, BE)      | payload_len   |
  +-------+-------+-------+-------+-------------------------------+ (u32, BE)     |
                                                                  +---------------+
```

Başlık 16 bayttır (4 baytın katı). Alanlar bayt bayt okunmalı/yazılmalıdır; derleyici
struct hizalamasına veya `#pragma pack`'e güvenilmez (ör. Rust'ta `u64::from_be_bytes`,
Kotlin'de `ByteBuffer.order(ByteOrder.BIG_ENDIAN)`).

### 2.2 `packet_type`

| Değer | İsim | Yön | Payload |
|---|---|---|---|
| `0x01` | VIDEO | host → istemci | HEVC/H.265 veya H.264 Annex-B erişim birimi (§3.1) |
| `0x02` | AUDIO | host → istemci | Tek bir ham Opus paketi, 48 kHz stereo (§3.2) |
| `0x03` | CONTROL | iki yönlü | UTF-8 JSON nesnesi (§4, §5) |
| `0x04` | INPUT | istemci → host | İkili S-Pen / çoklu dokunma payload'ı (§6). İsteğe bağlı |
| diğer | — | — | Rezerve |

**Bilinmeyen tip kuralı:** Alıcı, tanımadığı bir `packet_type` görürse `payload_len` kadar
baytı okuyup atlar ve bağlantıyı **kapatmaz**. (Bu, `0x04` ve gelecekteki tiplerin geriye
uyumlu eklenmesini sağlar.)

### 2.3 `flags`

| Bit | Maske | İsim | Anlamı |
|---|---|---|---|
| 0 | `0x01` | KEYFRAME | VIDEO: Bu erişim birimi bir IDR (anahtar kare) içerir |
| 1–7 | `0xFE` | — | Rezerve. Gönderen **0** yazar, alıcı **yok sayar** |

- `0x00` = normal kare, `0x01` = keyframe (IDR).
- `KEYFRAME` biti yalnızca `VIDEO` paketlerinde anlamlıdır; diğer tiplerde gönderen 0 yazar.

### 2.4 `timestamp_us`

- Birim: mikrosaniye, işaretsiz 64 bit.
- **VIDEO / AUDIO:** Host'un monotonik saati (Windows `QueryPerformanceCounter`, µs'ye
  çevrilmiş) üzerinden, içeriğin **yakalandığı** an. Video ve ses **aynı saati** kullanır;
  istemci A/V senkronunu bu değerlerle yapar. Başlangıç noktası (epoch) keyfidir; yalnızca
  farklar anlamlıdır. Aynı akış içinde monoton artmayan değerler geçerlidir ama beklenmez.
- **CONTROL:** Gönderenin kendi monotonik saatindeki gönderim anı (bilgi amaçlı; ping/pong
  ölçümü JSON içindeki alanlarla yapılır, bkz. §5.3).

### 2.5 `payload_len` ve Sınırlar

- `0` geçerlidir (boş payload).
- Üst sınır: **16 MiB (`0x0100_0000`)**. Daha büyük bir değer görüldüğünde alıcı akışın
  bozulduğunu varsayar ve bağlantıyı kapatır.
- CONTROL paketleri için üst sınır: **64 KiB**.

### 2.6 Doğrulama

Alıcı her başlıkta `magic == 0x55 0x44` kontrolü yapar. Eşleşmezse akış senkronu
kaybolmuştur: yeniden senkronizasyon **denenmez**, bağlantı kapatılır ve yeniden kurulur.

### 2.7 Örnek Başlıklar (hex)

VIDEO, keyframe, `timestamp_us = 1 000 000` (`0x0F4240`), `payload_len = 123 456` (`0x01E240`):

```
55 44 01 01  00 00 00 00 00 0F 42 40  00 01 E2 40
```

AUDIO, normal, `timestamp_us = 1 010 000` (`0x0F6950`), `payload_len = 160` (`0xA0`):

```
55 44 02 00  00 00 00 00 00 0F 69 50  00 00 00 A0
```

---

## 3. Medya Payload'ları

### 3.1 VIDEO (`0x01`) — HEVC / H.264 Annex-B

- Bir paket = **tam olarak bir erişim birimi (access unit / bir kare)**. Kareler birden fazla
  pakete bölünmez, birden fazla kare tek pakette birleştirilmez.
- NAL birimleri Annex-B başlangıç kodlarıyla ayrılır (`00 00 00 01` veya `00 00 01`).
- `KEYFRAME` bayrağı taşıyan her paket, IDR NAL'ından **önce** aynı payload içinde parametre
  setlerini içerir (HEVC için **VPS, SPS ve PPS**; H.264 için **SPS ve PPS**). Böylece istemci,
  ayrı bir "codec config" mesajına ihtiyaç duymadan herhangi bir keyframe'den decoder'ı
  (yeniden) başlatabilir.
- Akıştaki **ilk VIDEO paketi her zaman keyframe'dir.**
- B-frame kullanılmaz (düşük gecikme): çözme sırası = gösterim sırası.
- Profil: HEVC Main (8-bit 4:2:0) veya H.264 Baseline/Main/High (8-bit 4:2:0). Main10 v1 kapsamı dışındadır.
- İstemci, `KEYFRAME` gelene kadar keyframe olmayan paketleri atar.
- **Değişken kare hızı:** Host yalnızca ekran içeriği veya fare imleci değiştiğinde kare
  gönderir (DXGI Desktop Duplication). `config.video.fps` bir **üst sınırdır**; durağan ekranda
  saniyelerce VIDEO paketi gelmeyebilir. İstemci son kareyi göstermeye devam eder ve bunu hata
  saymaz. Kareler arası süre `timestamp_us` farkından okunur.
- `config.video.width`/`height` her zaman çift sayıdır; fare imleci görüntüye gömülü gelir.

### 3.2 AUDIO (`0x02`) — Opus

- Bir paket = **tek bir ham Opus paketi** (RFC 6716). Ogg/WebM kapsayıcısı **yoktur**.
- Sabit parametreler: **48 000 Hz, 2 kanal (stereo)**.
- Kare süresi `CONFIG.audio.frame_ms` ile bildirilir (varsayılan **10 ms** = 480 örnek/kanal).
- `timestamp_us`, paketin ilk örneğinin yakalanma anıdır.
- `flags` = `0x00`.

---

## 4. Bağlantı ve Handshake Akışı

### 4.1 Sıra Diyagramı

```
 Android (istemci, TCP listen)                     Windows host (TCP connect)
 -----------------------------                     ---------------------------
         |                                                    |
         |  <------------- TCP connect (adb forward) -------- |
         |                                                    |
         |  --- CONTROL {"type":"hello", ...} -------------->  |  (1) istemci ilk konuşur
         |                                                    |
         |                                 sanal ekranı (IddCx) hello'daki
         |                                 çözünürlük/yenileme hızında açar,
         |                                 encoder ve ses yakalamayı başlatır
         |                                                    |
         |  <-- CONTROL {"type":"config", ...} -------------- |  (2) seçilen parametreler
         |                                                    |
         |  decoder'ı config'e göre hazırlar                  |
         |                                                    |
         |  <-- VIDEO (flags=0x01, VPS+SPS+PPS+IDR) --------- |  (3) akış başlar
         |  <-- AUDIO ----------------------------------------- |
         |  <-- VIDEO (flags=0x00) --------------------------- |
         |  <-- ... ------------------------------------------- |
         |                                                    |
         |  --- CONTROL {"type":"ping"} --------------------->  |  (periyodik)
         |  <-- CONTROL {"type":"pong"} ---------------------- |
```

### 4.2 Kurallar

1. TCP bağlantısı kurulur kurulmaz **istemci** `hello` gönderir. Host bağlantıda ilk
   konuşan taraf değildir.
2. Host, `hello` için **3 saniye** bekler. Gelmezse (veya bağlantı EOF olursa) bağlantıyı
   kapatır ve yeniden dener (bkz. §1 ADB forward tuzağı).
3. Host `hello`'yu doğrular:
   - `version` desteklenmiyorsa → `error` gönderir (`code: "unsupported_version"`) ve kapatır.
   - İstenen çözünürlük/hız desteklenmiyorsa → desteklenen en yakın değeri seçer ve
     `config` içinde bildirir (istemci `config`'teki değerlere uyar; hello'dakine değil).
4. Host sanal ekranı açtıktan ve encoder'ı hazırladıktan **sonra** `config` gönderir.
   `config`'ten önce hiçbir VIDEO/AUDIO paketi gönderilmez.
5. `config`'ten sonraki ilk VIDEO paketi keyframe'dir.
6. İstemci `config` için **10 saniye** bekler (sanal ekran oluşturma yavaş olabilir).
   Gelmezse bağlantıyı kapatır ve yeniden dinlemeye döner.
7. Bağlantı herhangi bir taraftan kapanırsa host sanal ekranı kaldırır (veya devre dışı
   bırakır) ve yeniden bağlanma döngüsüne döner. Oturum durumu taşınmaz; her bağlantı yeni
   bir handshake ile başlar.

---

## 5. CONTROL (`0x03`) Mesajları

Payload, tek bir UTF-8 JSON nesnesidir (BOM yok, sonda `\0` yok). Her nesnede zorunlu bir
`"type"` alanı bulunur. Alıcı bilinmeyen `type` değerlerini ve bilinmeyen alanları **yok
sayar** (ileri uyumluluk).

### 5.1 `hello` — istemci → host

```json
{
  "type": "hello",
  "version": 1,
  "device": {
    "manufacturer": "samsung",
    "model": "SM-X910",
    "android_sdk": 34
  },
  "display": {
    "width": 2560,
    "height": 1600,
    "refresh_rates": [120, 60],
    "density_dpi": 274
  },
  "video": {
    "codecs": ["hevc", "h264"],
    "max_bitrate_kbps": 80000
  },
  "audio": {
    "codecs": ["opus"]
  }
}
```

| Alan | Tip | Zorunlu | Açıklama |
|---|---|---|---|
| `version` | int | ✔ | Protokol sürümü, v1 için `1` |
| `display.width` / `display.height` | int | ✔ | Fiziksel piksel, cihazın **yatay (landscape)** yönelimindeki değerler (`width ≥ height`) |
| `display.refresh_rates` | int[] | ✔ | Desteklenen yenileme hızları (Hz), **tercih sırasına göre** (ilk = en çok tercih edilen) |
| `display.density_dpi` | int | — | Host'un ölçek (DPI) önerisi için |
| `video.codecs` | string[] | ✔ | Tercih sırasına göre desteklenen video codec'leri (örn. `["hevc", "h264"]`; `hevc` tercih edilir) |
| `video.max_bitrate_kbps` | int | — | Decoder/USB için üst sınır önerisi |
| `audio.codecs` | string[] | ✔ | v1'de `["opus"]`; ses istenmiyorsa `[]` |
| `device.*` | — | — | Bilgi amaçlı (log) |

### 5.2 `config` — host → istemci

```json
{
  "type": "config",
  "version": 1,
  "video": {
    "codec": "hevc",
    "width": 2560,
    "height": 1600,
    "fps": 120,
    "bitrate_kbps": 40000
  },
  "audio": {
    "codec": "opus",
    "sample_rate": 48000,
    "channels": 2,
    "frame_ms": 10
  }
}
```

- `video.width`/`height`/`fps`: Sanal ekranın ve kodlanmış akışın **gerçek** değerleri.
  İstemci decoder'ı bu değerlerle yapılandırır.
- `audio`: Ses gönderilmeyecekse `null`.
- Host oturum ortasında parametreleri değiştirirse (ör. bitrate dışında bir değer) yeni bir
  `config` gönderir; ardından gelen ilk VIDEO paketi keyframe'dir.

### 5.3 `ping` / `pong` — gecikme ve saat ofseti ölçümü

İstemci, oturum boyunca **1 saniyede bir** `ping` gönderir:

```json
{ "type": "ping", "seq": 42, "client_time_us": 987654321 }
```

Host, mümkün olan en kısa sürede `pong` ile yanıt verir:

```json
{ "type": "pong", "seq": 42, "client_time_us": 987654321, "host_time_us": 123456789 }
```

- `client_time_us`: istemcinin monotonik saati (`SystemClock.elapsedRealtimeNanos()/1000`),
  host bunu **değiştirmeden** geri yollar.
- `host_time_us`: host'un `pong` gönderdiği andaki saat (VIDEO/AUDIO `timestamp_us` ile
  **aynı** saat).
- İstemci hesaplar:
  `rtt = now − client_time_us`,
  `offset ≈ host_time_us − (client_time_us + rtt/2)`.
  Böylece medya `timestamp_us` değerlerini kendi saatine çevirip uçtan uca gecikmeyi ölçebilir.
- Host **5 saniye** boyunca hiçbir `ping` almazsa bağlantıyı ölü sayıp kapatabilir.

### 5.4 `request_keyframe` — istemci → host

```json
{ "type": "request_keyframe" }
```

Decoder hatası veya kare kaybı sonrası istemci gönderir. Host bir sonraki kareyi IDR olarak
kodlar (`KEYFRAME` bayraklı). Host, art arda gelen istekleri birleştirebilir
(ör. 100 ms içinde en fazla bir IDR).

### 5.5 `error` — iki yönlü

```json
{ "type": "error", "code": "unsupported_version", "message": "host supports version 1 only" }
```

| `code` | Anlam |
|---|---|
| `unsupported_version` | Protokol sürümü uyumsuz |
| `unsupported_codec` | Ortak codec yok |
| `display_failed` | Host sanal ekranı oluşturamadı |
| `internal` | Diğer |

`error` gönderen taraf ardından bağlantıyı kapatır.

---

## 6. INPUT (`0x04`) — S-Pen ve çoklu dokunma (istemci → host)

İstemci, video yüzeyindeki kalem ve parmak olaylarını ikili (binary) INPUT paketleriyle
gönderir. Protokol sürümü **1** kalır: INPUT isteğe bağlıdır. Eski bir host bu paketleri §2.2
kuralına göre atlar. Başlıktaki `timestamp_us`, istemcinin monotonik olay zamanıdır (bilgi
amaçlı), `flags` = `0x00`.

Koordinatlar **video karesine göre normalizedir**: `0` = sol/üst kenar, `65535` = sağ/alt kenar.
Host bunları yakalanan monitörün masaüstü dikdörtgenine eşler. Tüm alanlar Big-Endian'dır.

### 6.1 PEN (`kind = 1`, 16 bayt)

```
 Offset  Boyut  Alan        Tip   Açıklama
   0      1     kind        u8    1
   1      1     state       u8    Bit maskesi (aşağıda)
   2      2     x           u16   0..65535
   4      2     y           u16   0..65535
   6      2     pressure    u16   0..65535 = 0.0..1.0 (temas yokken 0)
   8      2     tilt_x      i16   Derecenin yüzde biri, -9000..9000; + = kalemin üstü sağa yatık
  10      2     tilt_y      i16   Derecenin yüzde biri, -9000..9000; + = kullanıcıya (aşağı) yatık
  12      4     reserved    u32   0
```

| `state` biti | İsim | Anlamı |
|---|---|---|
| `0x01` | IN_RANGE | Kalem ekranın algılama menzilinde (hover). Temas sırasında da 1 |
| `0x02` | CONTACT | Uç (veya silgi) ekrana değiyor |
| `0x04` | BARREL | Kalemin yan tuşu basılı |
| `0x08` | ERASER | Silgi ucu / silgi modu |

- `state = 0`: kalem menzilden çıktı.
- İstemci, Android'in topladığı ara örnekleri (historical samples) de eskiden yeniye ayrı PEN
  paketleri olarak gönderir.
- Host, `state` geçişlerinden Windows işaretçi akışını üretir: menzile girme / hover → temas
  (DOWN) → sürükleme → kaldırma (UP) → menzilden çıkma.

### 6.2 TOUCH (`kind = 2`, 2 + 8·n bayt)

```
 Offset  Boyut  Alan        Tip   Açıklama
   0      1     kind        u8    2
   1      1     n           u8    Temas sayısı, 0..10
   2+8i   1     id          u8    Parmak yüzeyde kaldıkça sabit kimlik
   3+8i   1     state       u8    0x01 CONTACT, 0x02 CANCELED
   4+8i   2     x           u16   0..65535
   6+8i   2     y           u16   0..65535
   8+8i   2     pressure    u16   0..65535
```

- Her paket o andaki **tüm** parmakları içerir.
- `CONTACT` biti olmadan gönderilen parmak o olayda kaldırılmıştır.
- Pakette artık yer almayan parmak da kaldırılmış sayılır.
- `CANCELED`: hareket iptal edildi (örneğin avuç reddi). Host, tıklama üretmeden bırakır.
- Kalem menzildeyken istemci parmak dokunuşlarını göndermez (avuç reddi). Kalem geldiğinde
  süren parmak hareketini `CANCELED` ile kapatır.
- 10'dan fazla temas yok sayılır.

### 6.3 Örnek (hex)

Kalem temas halinde: `x = 0.5`, `y = 0.25`, basınç ≈ `0.5`, tilt_x = `+30°`, tilt_y = `−10°`:

```
55 44 04 00  <timestamp_us 8 bayt>  00 00 00 10
01 03 80 00  40 00 7F FF  0B B8 FC 18  00 00 00 00
```

### 6.4 Host davranışı (Windows)

- Kalem ve dokunma, `CreateSyntheticPointerDevice(PT_PEN, 1)` ve
  `CreateSyntheticPointerDevice(PT_TOUCH, 10)` ile oluşturulan sanal aygıtlara
  `InjectSyntheticPointerInput` ile verilir (Windows 10 1809+).
- Basınç `0..1024` aralığına ölçeklenir. Eğim tam dereceye çevrilir. BARREL ikinci düğme
  olarak gider. ERASER, Windows'ta `PEN_FLAG_INVERTED` (temasta ayrıca `PEN_FLAG_ERASER`) olur.
- Aygıt oluşturulamazsa veya enjeksiyon reddedilirse (ör. UIPI: yönetici olarak çalışan bir
  pencere) host bunu loglar ve akışa devam eder.
- Bağlantı koptuğunda kalem ve tüm parmaklar kaldırılır; basılı girdi kalmaz.

---

## 7. Uygulayıcı Kontrol Listesi

**Host (Windows / Rust)**
- [ ] `adb forward tcp:27183 tcp:27183`, `127.0.0.1:27183`'e connect, `TCP_NODELAY`
- [ ] `hello` bekle (3 s), doğrula, sanal ekranı aç, `config` gönder
- [ ] İlk VIDEO keyframe; her keyframe'de VPS+SPS+PPS
- [ ] Video ve ses için aynı QPC tabanlı µs saati
- [ ] `ping` → `pong`, `request_keyframe` → IDR
- [ ] Bilinmeyen `packet_type` → atla
- [ ] INPUT (§6) → sanal kalem / dokunmatik aygıta enjekte et; bozuk payload'ı yok say

**İstemci (Android / Kotlin+NDK)**
- [ ] `127.0.0.1:27183` üzerinde listen, `TCP_NODELAY`
- [ ] Bağlantıda hemen `hello` gönder, `config` bekle (10 s)
- [ ] `magic` kontrolü, `payload_len` sınır kontrolü (16 MiB / CONTROL 64 KiB)
- [ ] Keyframe gelene kadar video paketlerini at
- [ ] 1 Hz `ping`, decoder hatasında `request_keyframe`
- [ ] Bilinmeyen `packet_type` ve JSON alanlarını yok say
- [ ] Video yüzeyindeki kalem / parmak olaylarını INPUT (§6) olarak gönder (UI thread'i bloklamadan)
