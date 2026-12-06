//! INPUT (`0x04`) packets → Windows synthetic pointer devices (PT_PEN, PT_TOUCH).
//!
//! The tablet sends normalized pen samples and touch frames (`ud_protocol::input`). They are
//! mapped onto the streamed monitor's desktop rectangle and injected with
//! `InjectSyntheticPointerInput` (Windows 10 1809+). Pen pressure (0..1024) and tilt reach apps
//! through the regular pointer / Windows Ink stack, so drawing apps see a pressure digitizer.
//!
//! No administrator rights are needed. UIPI still blocks injection into elevated windows; such
//! failures are logged (rate limited) and the stream keeps running.

use std::time::{Duration, Instant};

use ud_protocol::input::{
    InputEvent, PenSample, TouchContact, MAX_CONTACTS, PEN_BARREL, PEN_CONTACT, PEN_ERASER, PEN_IN_RANGE, TOUCH_CANCELED,
    TOUCH_CONTACT,
};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_DEFAULT,
    POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAGS, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_FIRSTBUTTON,
    POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_PRIMARY, POINTER_FLAG_SECONDBUTTON, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_MASK_PRESSURE, PEN_MASK_TILT_X, PEN_MASK_TILT_Y, PT_PEN,
    PT_TOUCH, TOUCH_MASK_CONTACTAREA, TOUCH_MASK_PRESSURE,
};

use crate::display;

/// Windows pen pressure range.
const PEN_PRESSURE_MAX: u32 = 1024;
/// Re-read the monitor rectangle at most this often (mode / layout changes).
const RECT_REFRESH: Duration = Duration::from_secs(1);
/// Half-size of the reported finger contact area, in pixels.
const CONTACT_HALF: i32 = 4;

const fn f(flags: &[POINTER_FLAGS]) -> u32 {
    let mut v = 0;
    let mut i = 0;
    while i < flags.len() {
        v |= flags[i].0;
        i += 1;
    }
    v
}
const PEN_HOVER: u32 = f(&[POINTER_FLAG_INRANGE, POINTER_FLAG_UPDATE]);
const PEN_DOWN: u32 = f(&[POINTER_FLAG_INRANGE, POINTER_FLAG_INCONTACT, POINTER_FLAG_DOWN, POINTER_FLAG_FIRSTBUTTON]);
const PEN_DRAG: u32 = f(&[POINTER_FLAG_INRANGE, POINTER_FLAG_INCONTACT, POINTER_FLAG_UPDATE, POINTER_FLAG_FIRSTBUTTON]);
const PEN_UP_IN_RANGE: u32 = f(&[POINTER_FLAG_INRANGE, POINTER_FLAG_UP]);
/// Out of range: an update without INRANGE.
const PEN_LEAVE: u32 = POINTER_FLAG_UPDATE.0;
const TOUCH_DOWN: u32 = f(&[POINTER_FLAG_INRANGE, POINTER_FLAG_INCONTACT, POINTER_FLAG_DOWN]);
const TOUCH_MOVE: u32 = f(&[POINTER_FLAG_INRANGE, POINTER_FLAG_INCONTACT, POINTER_FLAG_UPDATE]);
const TOUCH_UP: u32 = POINTER_FLAG_UP.0;

/// One pen frame for Windows: pointer flags, pen flags, normalized sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PenFrame {
    pub pointer_flags: u32,
    pub pen_flags: u32,
    pub sample: PenSample,
}

/// Turns pen samples (state bits) into the DOWN / UPDATE / UP pointer-flag sequence.
#[derive(Debug, Default)]
pub struct PenTracker {
    in_range: bool,
    contact: bool,
}

impl PenTracker {
    /// Returns up to two frames (lift and leave range in one sample → UP, then LEAVE).
    pub fn feed(&mut self, s: PenSample) -> ([Option<PenFrame>; 2], usize) {
        let contact = s.state & PEN_CONTACT != 0;
        let in_range = contact || s.state & PEN_IN_RANGE != 0;
        let eraser = s.state & PEN_ERASER != 0;
        let barrel = s.state & PEN_BARREL != 0;
        let mut pen_flags = 0;
        if eraser {
            pen_flags |= PEN_FLAG_INVERTED | if contact { PEN_FLAG_ERASER } else { 0 };
        }
        if barrel {
            pen_flags |= PEN_FLAG_BARREL;
        }
        let extra = if barrel { POINTER_FLAG_SECONDBUTTON.0 } else { 0 };
        let mut out = [None, None];
        let mut n = 0;
        let mut push = |pointer_flags: u32| {
            out[n] = Some(PenFrame { pointer_flags, pen_flags, sample: s });
            n += 1;
        };
        match (self.contact, contact) {
            (false, true) => push(PEN_DOWN | extra),
            (true, true) => push(PEN_DRAG | extra),
            (true, false) => {
                push(PEN_UP_IN_RANGE);
                if !in_range {
                    push(PEN_LEAVE);
                }
            }
            (false, false) if in_range => push(PEN_HOVER | extra),
            (false, false) if self.in_range => push(PEN_LEAVE),
            (false, false) => {}
        }
        self.contact = contact;
        self.in_range = in_range;
        (out, n)
    }

    /// Frames that end whatever is in progress (session end).
    pub fn release(&mut self) -> Option<PenSample> {
        (self.in_range || self.contact).then(|| PenSample { state: 0, ..Default::default() })
    }
}

/// One touch contact for Windows: slot (synthetic pointer id), pointer flags, normalized contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TouchFrame {
    pub slot: u32,
    pub pointer_flags: u32,
    pub contact: TouchContact,
}

/// Maps client contact ids to synthetic slots and derives DOWN / UPDATE / UP per contact.
#[derive(Debug, Default)]
pub struct TouchTracker {
    /// Client id per slot.
    slots: [Option<u8>; MAX_CONTACTS],
    /// Last known contact per slot (for UP of contacts the client forgot to report).
    last: [TouchContact; MAX_CONTACTS],
    primary: Option<usize>,
}

impl TouchTracker {
    /// Fills `out` and returns how many frames to inject (0 = nothing to do).
    pub fn feed(&mut self, contacts: &[TouchContact], out: &mut [TouchFrame; MAX_CONTACTS]) -> usize {
        let mut n = 0;
        let mut seen = [false; MAX_CONTACTS];
        for c in contacts {
            let existing = self.slots.iter().position(|s| *s == Some(c.id));
            if c.state & TOUCH_CONTACT != 0 && c.state & TOUCH_CANCELED == 0 {
                let (slot, flags) = match existing {
                    Some(slot) => (slot, TOUCH_MOVE),
                    None => match self.slots.iter().position(Option::is_none) {
                        Some(slot) => {
                            self.slots[slot] = Some(c.id);
                            if self.primary.is_none() {
                                self.primary = Some(slot);
                            }
                            (slot, TOUCH_DOWN)
                        }
                        None => continue, // more fingers than slots
                    },
                };
                seen[slot] = true;
                self.last[slot] = *c;
                out[n] = TouchFrame { slot: slot as u32, pointer_flags: flags | self.primary_flag(slot), contact: *c };
                n += 1;
            } else if let Some(slot) = existing {
                let cancel = if c.state & TOUCH_CANCELED != 0 { POINTER_FLAG_CANCELED.0 } else { 0 };
                seen[slot] = true;
                out[n] = TouchFrame { slot: slot as u32, pointer_flags: TOUCH_UP | cancel | self.primary_flag(slot), contact: *c };
                n += 1;
                self.free(slot);
            }
        }
        // Contacts the client stopped reporting are lifted.
        for slot in 0..MAX_CONTACTS {
            if self.slots[slot].is_some() && !seen[slot] && n < MAX_CONTACTS {
                out[n] = TouchFrame { slot: slot as u32, pointer_flags: TOUCH_UP | self.primary_flag(slot), contact: self.last[slot] };
                n += 1;
                self.free(slot);
            }
        }
        n
    }

    fn primary_flag(&self, slot: usize) -> u32 {
        if self.primary == Some(slot) { POINTER_FLAG_PRIMARY.0 } else { 0 }
    }

    fn free(&mut self, slot: usize) {
        self.slots[slot] = None;
        if self.primary == Some(slot) {
            self.primary = None;
        }
    }
}

/// Maps 0..65535 onto `origin .. origin + size - 1`.
pub fn to_pixel(v: u16, origin: i32, size: u32) -> i32 {
    origin + ((v as u64 * size.saturating_sub(1) as u64 + 32767) / 65535) as i32
}

struct Device(HSYNTHETICPOINTERDEVICE);
impl Drop for Device {
    fn drop(&mut self) {
        unsafe { DestroySyntheticPointerDevice(self.0) }
    }
}

/// Lazily created synthetic devices for one streaming session.
pub struct Injector {
    gdi: String,
    rect: Option<(i32, i32, u32, u32)>,
    rect_at: Option<Instant>,
    pen: Option<Device>,
    touch: Option<Device>,
    pen_disabled: bool,
    touch_disabled: bool,
    pen_tracker: PenTracker,
    touch_tracker: TouchTracker,
    touch_frames: [TouchFrame; MAX_CONTACTS],
    infos: [POINTER_TYPE_INFO; MAX_CONTACTS],
    failures: u32,
    last_failure_log: Option<Instant>,
}

impl Injector {
    /// `pen` / `touch` false: that input kind is ignored (GUI toggles, `--no-pen`, `--no-touch`).
    pub fn new(gdi: String, pen: bool, touch: bool) -> Self {
        Self {
            gdi,
            rect: None,
            rect_at: None,
            pen: None,
            touch: None,
            pen_disabled: !pen,
            touch_disabled: !touch,
            pen_tracker: PenTracker::default(),
            touch_tracker: TouchTracker::default(),
            touch_frames: [TouchFrame::default(); MAX_CONTACTS],
            infos: [POINTER_TYPE_INFO::default(); MAX_CONTACTS],
            failures: 0,
            last_failure_log: None,
        }
    }

    /// Handles one INPUT payload. Malformed payloads are ignored.
    pub fn handle(&mut self, payload: &[u8]) {
        match InputEvent::decode(payload) {
            Some(InputEvent::Pen(s)) => self.pen_sample(s),
            Some(InputEvent::Touch { count, contacts }) => self.touch_frame(&contacts[..count]),
            None => log::debug!("bilinmeyen/bozuk INPUT paketi ({} bayt) yok sayıldı", payload.len()),
        }
    }

    fn rect(&mut self) -> Option<(i32, i32, u32, u32)> {
        if self.rect_at.is_none_or(|t| t.elapsed() >= RECT_REFRESH) {
            self.rect = display::desktop_rect(&self.gdi);
            self.rect_at = Some(Instant::now());
        }
        self.rect
    }

    fn device(slot: &mut Option<Device>, disabled: &mut bool, kind: &str, create: impl FnOnce() -> windows::core::Result<HSYNTHETICPOINTERDEVICE>) -> Option<HSYNTHETICPOINTERDEVICE> {
        if slot.is_none() && !*disabled {
            match create() {
                Ok(h) => {
                    log::info!("Girdi: sanal {kind} aygıtı oluşturuldu");
                    *slot = Some(Device(h));
                }
                Err(e) => {
                    log::warn!("Girdi: sanal {kind} aygıtı oluşturulamadı ({e}); {kind} girdisi devre dışı (Windows 10 1809+ gerekir)");
                    *disabled = true;
                }
            }
        }
        slot.as_ref().map(|d| d.0)
    }

    fn pen_sample(&mut self, s: PenSample) {
        let Some(dev) = Self::device(&mut self.pen, &mut self.pen_disabled, "kalem", || unsafe {
            CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT)
        }) else {
            return;
        };
        let Some(rect) = self.rect() else { return };
        let (frames, n) = self.pen_tracker.feed(s);
        for frame in frames.iter().take(n).flatten() {
            self.infos[0] = pen_info(frame, rect);
            self.inject(dev, 1);
        }
    }

    fn touch_frame(&mut self, contacts: &[TouchContact]) {
        let Some(dev) = Self::device(&mut self.touch, &mut self.touch_disabled, "dokunmatik", || unsafe {
            CreateSyntheticPointerDevice(PT_TOUCH, MAX_CONTACTS as u32, POINTER_FEEDBACK_DEFAULT)
        }) else {
            return;
        };
        let Some(rect) = self.rect() else { return };
        let n = self.touch_tracker.feed(contacts, &mut self.touch_frames);
        for i in 0..n {
            self.infos[i] = touch_info(&self.touch_frames[i], rect);
        }
        if n > 0 {
            self.inject(dev, n);
        }
    }

    fn inject(&mut self, dev: HSYNTHETICPOINTERDEVICE, n: usize) {
        if let Err(e) = unsafe { InjectSyntheticPointerInput(dev, &self.infos[..n]) } {
            self.failures += 1;
            if self.last_failure_log.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
                log::warn!(
                    "Girdi enjekte edilemedi ({e}); {} hata. Yönetici olarak çalışan pencerelere girdi gitmez (UIPI)",
                    self.failures
                );
                self.last_failure_log = Some(Instant::now());
            }
        }
    }
}

impl Drop for Injector {
    /// Lifts the pen and every finger so nothing stays "pressed" after a disconnect.
    fn drop(&mut self) {
        if self.pen.is_some() {
            if let Some(s) = self.pen_tracker.release() {
                self.pen_sample(s);
            }
        }
        if self.touch.is_some() {
            self.touch_frame(&[]);
        }
    }
}

/// `--self-test`: creates and removes both synthetic devices and checks the monitor mapping.
/// Injects nothing, so the user's pointer is not moved and nothing is clicked.
pub fn self_test(gdi: &str) -> anyhow::Result<String> {
    let rect = display::desktop_rect(gdi).ok_or_else(|| anyhow::anyhow!("{gdi} masaüstü dikdörtgeni okunamadı"))?;
    let pen = unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) }.map(Device);
    let touch = unsafe { CreateSyntheticPointerDevice(PT_TOUCH, MAX_CONTACTS as u32, POINTER_FEEDBACK_DEFAULT) }.map(Device);
    let state = |r: &windows::core::Result<Device>| match r {
        Ok(_) => "ok".to_string(),
        Err(e) => format!("HATA ({e})"),
    };
    let report = format!(
        "{gdi} = ({}, {}) {}x{}; PT_PEN: {}, PT_TOUCH({MAX_CONTACTS}): {}",
        rect.0,
        rect.1,
        rect.2,
        rect.3,
        state(&pen),
        state(&touch)
    );
    if pen.is_err() || touch.is_err() {
        anyhow::bail!(report);
    }
    Ok(report)
}

fn pointer_info(kind: windows::Win32::UI::WindowsAndMessaging::POINTER_INPUT_TYPE, id: u32, flags: u32, pt: POINT) -> POINTER_INFO {
    POINTER_INFO { pointerType: kind, pointerId: id, pointerFlags: POINTER_FLAGS(flags), ptPixelLocation: pt, ..Default::default() }
}

fn pen_info(frame: &PenFrame, (left, top, w, h): (i32, i32, u32, u32)) -> POINTER_TYPE_INFO {
    let s = frame.sample;
    let pt = POINT { x: to_pixel(s.x, left, w), y: to_pixel(s.y, top, h) };
    let in_contact = frame.pointer_flags & POINTER_FLAG_INCONTACT.0 != 0;
    let pressure = if in_contact { (s.pressure as u32 * PEN_PRESSURE_MAX).div_ceil(65535).max(1) } else { 0 };
    POINTER_TYPE_INFO {
        r#type: PT_PEN,
        Anonymous: POINTER_TYPE_INFO_0 {
            penInfo: POINTER_PEN_INFO {
                pointerInfo: pointer_info(PT_PEN, 0, frame.pointer_flags, pt),
                penFlags: frame.pen_flags,
                penMask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
                pressure,
                rotation: 0,
                tiltX: (s.tilt_x as i32 / 100).clamp(-90, 90),
                tiltY: (s.tilt_y as i32 / 100).clamp(-90, 90),
            },
        },
    }
}

fn touch_info(frame: &TouchFrame, (left, top, w, h): (i32, i32, u32, u32)) -> POINTER_TYPE_INFO {
    let c = frame.contact;
    let pt = POINT { x: to_pixel(c.x, left, w), y: to_pixel(c.y, top, h) };
    let area = RECT { left: pt.x - CONTACT_HALF, top: pt.y - CONTACT_HALF, right: pt.x + CONTACT_HALF, bottom: pt.y + CONTACT_HALF };
    POINTER_TYPE_INFO {
        r#type: PT_TOUCH,
        Anonymous: POINTER_TYPE_INFO_0 {
            touchInfo: POINTER_TOUCH_INFO {
                pointerInfo: pointer_info(PT_TOUCH, frame.slot, frame.pointer_flags, pt),
                touchFlags: 0,
                touchMask: TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE,
                rcContact: area,
                rcContactRaw: area,
                orientation: 0,
                pressure: (c.pressure as u32 * PEN_PRESSURE_MAX).div_ceil(65535).clamp(1, PEN_PRESSURE_MAX),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pen(state: u8) -> PenSample {
        PenSample { state, x: 100, y: 200, pressure: 30000, tilt_x: 1500, tilt_y: -500 }
    }

    fn flags(r: ([Option<PenFrame>; 2], usize)) -> Vec<u32> {
        r.0.iter().take(r.1).flatten().map(|f| f.pointer_flags).collect()
    }

    #[test]
    fn pen_hover_down_drag_up_leave() {
        let mut t = PenTracker::default();
        assert_eq!(flags(t.feed(pen(PEN_IN_RANGE))), vec![PEN_HOVER]);
        assert_eq!(flags(t.feed(pen(PEN_IN_RANGE | PEN_CONTACT))), vec![PEN_DOWN]);
        assert_eq!(flags(t.feed(pen(PEN_IN_RANGE | PEN_CONTACT))), vec![PEN_DRAG]);
        assert_eq!(flags(t.feed(pen(PEN_IN_RANGE))), vec![PEN_UP_IN_RANGE]);
        assert_eq!(flags(t.feed(pen(0))), vec![PEN_LEAVE]);
        assert!(flags(t.feed(pen(0))).is_empty(), "already out of range");
    }

    #[test]
    fn pen_lift_and_leave_in_one_sample_and_buttons() {
        let mut t = PenTracker::default();
        let r = t.feed(pen(PEN_CONTACT | PEN_BARREL | PEN_ERASER));
        let f0 = r.0[0].unwrap();
        assert_eq!(f0.pointer_flags, PEN_DOWN | POINTER_FLAG_SECONDBUTTON.0);
        assert_eq!(f0.pen_flags, PEN_FLAG_INVERTED | PEN_FLAG_ERASER | PEN_FLAG_BARREL);
        assert_eq!(flags(t.feed(pen(0))), vec![PEN_UP_IN_RANGE, PEN_LEAVE]);
        assert_eq!(t.release(), None);
    }

    fn c(id: u8, down: bool) -> TouchContact {
        TouchContact { id, state: if down { TOUCH_CONTACT } else { 0 }, x: 1, y: 2, pressure: 100 }
    }

    #[test]
    fn touch_down_move_up_with_primary_and_slots() {
        let mut t = TouchTracker::default();
        let mut out = [TouchFrame::default(); MAX_CONTACTS];
        let p = POINTER_FLAG_PRIMARY.0;

        assert_eq!(t.feed(&[c(5, true)], &mut out), 1);
        assert_eq!((out[0].slot, out[0].pointer_flags), (0, TOUCH_DOWN | p));

        assert_eq!(t.feed(&[c(5, true), c(9, true)], &mut out), 2);
        assert_eq!((out[0].slot, out[0].pointer_flags), (0, TOUCH_MOVE | p));
        assert_eq!((out[1].slot, out[1].pointer_flags), (1, TOUCH_DOWN));

        // Primary lifts; the second finger keeps its slot and does not become primary.
        assert_eq!(t.feed(&[c(5, false), c(9, true)], &mut out), 2);
        assert_eq!((out[0].slot, out[0].pointer_flags), (0, TOUCH_UP | p));
        assert_eq!((out[1].slot, out[1].pointer_flags), (1, TOUCH_MOVE));

        // A finger the client stops reporting is lifted.
        assert_eq!(t.feed(&[], &mut out), 1);
        assert_eq!((out[0].slot, out[0].pointer_flags), (1, TOUCH_UP));
        assert_eq!(t.feed(&[], &mut out), 0);
    }

    #[test]
    fn touch_cancel_and_overflow() {
        let mut t = TouchTracker::default();
        let mut out = [TouchFrame::default(); MAX_CONTACTS];
        let many: Vec<_> = (0..12).map(|i| c(i, true)).collect();
        assert_eq!(t.feed(&many, &mut out), MAX_CONTACTS, "extra fingers ignored");
        let cancel: Vec<_> = (0..12).map(|i| TouchContact { state: TOUCH_CANCELED, ..c(i, false) }).collect();
        assert_eq!(t.feed(&cancel, &mut out), MAX_CONTACTS);
        assert!(out.iter().all(|f| f.pointer_flags & POINTER_FLAG_CANCELED.0 != 0 && f.pointer_flags & TOUCH_UP != 0));
    }

    #[test]
    fn pixel_mapping_covers_the_monitor() {
        assert_eq!(to_pixel(0, 1920, 2560), 1920);
        assert_eq!(to_pixel(65535, 1920, 2560), 1920 + 2559);
        assert_eq!(to_pixel(32768, -1000, 1001), -500);
    }

    #[test]
    fn pen_info_scales_pressure_and_tilt() {
        let frame = PenFrame { pointer_flags: PEN_DRAG, pen_flags: 0, sample: pen(PEN_CONTACT) };
        let info = pen_info(&frame, (0, 0, 100, 100));
        let p = unsafe { info.Anonymous.penInfo };
        assert_eq!(p.pressure, (30000u32 * 1024).div_ceil(65535));
        assert_eq!((p.tiltX, p.tiltY), (15, -5));
        let hover = PenFrame { pointer_flags: PEN_HOVER, ..frame };
        assert_eq!(unsafe { pen_info(&hover, (0, 0, 100, 100)).Anonymous.penInfo }.pressure, 0);
    }
}
