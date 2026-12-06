//! INPUT (`0x04`) payloads, client → host (`docs/PROTOCOL.md` §6). Binary, big-endian.
//!
//! ```text
//! PEN   (16 bytes)                       TOUCH (2 + 8·n bytes)
//! 0   u8  kind = 1                       0   u8  kind = 2
//! 1   u8  state (PEN_*)                  1   u8  n (0..=MAX_CONTACTS)
//! 2   u16 x         0..65535 = 0.0..1.0  then n × 8 bytes:
//! 4   u16 y                                0 u8  id (stable while the finger is down)
//! 6   u16 pressure  0..65535 = 0.0..1.0    1 u8  state (TOUCH_*)
//! 8   i16 tilt_x    0.01°, -9000..9000     2 u16 x
//! 10  i16 tilt_y    0.01°, -9000..9000     4 u16 y
//! 12  u32 reserved (0)                     6 u16 pressure
//! ```

pub const KIND_PEN: u8 = 1;
pub const KIND_TOUCH: u8 = 2;
pub const PEN_LEN: usize = 16;
pub const TOUCH_CONTACT_LEN: usize = 8;
/// Most simultaneous touch contacts per packet (and per synthetic touch device).
pub const MAX_CONTACTS: usize = 10;

/// Pen within hover range of the screen (also set while in contact).
pub const PEN_IN_RANGE: u8 = 0x01;
/// Tip (or eraser) touching the screen.
pub const PEN_CONTACT: u8 = 0x02;
/// Side (barrel) button held.
pub const PEN_BARREL: u8 = 0x04;
/// Eraser end / eraser mode.
pub const PEN_ERASER: u8 = 0x08;

/// Finger touching. A contact sent without it was lifted in this frame.
pub const TOUCH_CONTACT: u8 = 0x01;
/// Gesture cancelled (e.g. palm rejection); treat as lifted without a click.
pub const TOUCH_CANCELED: u8 = 0x02;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PenSample {
    pub state: u8,
    pub x: u16,
    pub y: u16,
    pub pressure: u16,
    /// Hundredths of a degree; positive = top of the pen leans right.
    pub tilt_x: i16,
    /// Hundredths of a degree; positive = top of the pen leans towards the user (down).
    pub tilt_y: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TouchContact {
    pub id: u8,
    pub state: u8,
    pub x: u16,
    pub y: u16,
    pub pressure: u16,
}

/// A decoded INPUT payload. Touch contacts live in a fixed array (no heap allocation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    Pen(PenSample),
    Touch { count: usize, contacts: [TouchContact; MAX_CONTACTS] },
}

impl InputEvent {
    pub fn touch(list: &[TouchContact]) -> Self {
        let mut contacts = [TouchContact::default(); MAX_CONTACTS];
        let count = list.len().min(MAX_CONTACTS);
        contacts[..count].copy_from_slice(&list[..count]);
        InputEvent::Touch { count, contacts }
    }

    /// Parses one payload. `None` for unknown kinds or malformed lengths (skip, §2.2 spirit).
    pub fn decode(p: &[u8]) -> Option<Self> {
        let be16 = |i: usize| u16::from_be_bytes([p[i], p[i + 1]]);
        match *p.first()? {
            KIND_PEN if p.len() >= PEN_LEN => Some(InputEvent::Pen(PenSample {
                state: p[1],
                x: be16(2),
                y: be16(4),
                pressure: be16(6),
                tilt_x: be16(8) as i16,
                tilt_y: be16(10) as i16,
            })),
            KIND_TOUCH if p.len() >= 2 => {
                let n = p[1] as usize;
                if n > MAX_CONTACTS || p.len() < 2 + n * TOUCH_CONTACT_LEN {
                    return None;
                }
                let mut contacts = [TouchContact::default(); MAX_CONTACTS];
                for (i, c) in contacts.iter_mut().take(n).enumerate() {
                    let o = 2 + i * TOUCH_CONTACT_LEN;
                    *c = TouchContact { id: p[o], state: p[o + 1], x: be16(o + 2), y: be16(o + 4), pressure: be16(o + 6) };
                }
                Some(InputEvent::Touch { count: n, contacts })
            }
            _ => None,
        }
    }

    /// Serializes into `out` (cleared first, capacity reused).
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.clear();
        match self {
            InputEvent::Pen(s) => {
                out.extend_from_slice(&[KIND_PEN, s.state]);
                for v in [s.x, s.y, s.pressure, s.tilt_x as u16, s.tilt_y as u16, 0, 0] {
                    out.extend_from_slice(&v.to_be_bytes());
                }
            }
            InputEvent::Touch { count, contacts } => {
                out.extend_from_slice(&[KIND_TOUCH, *count as u8]);
                for c in &contacts[..*count] {
                    out.extend_from_slice(&[c.id, c.state]);
                    for v in [c.x, c.y, c.pressure] {
                        out.extend_from_slice(&v.to_be_bytes());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pen_matches_doc_example() {
        // PROTOCOL.md §6.3 example.
        let bytes = [0x01, 0x03, 0x80, 0x00, 0x40, 0x00, 0x7F, 0xFF, 0x0B, 0xB8, 0xFC, 0x18, 0, 0, 0, 0];
        let ev = InputEvent::decode(&bytes).unwrap();
        assert_eq!(
            ev,
            InputEvent::Pen(PenSample {
                state: PEN_IN_RANGE | PEN_CONTACT,
                x: 0x8000,
                y: 0x4000,
                pressure: 0x7FFF,
                tilt_x: 3000,
                tilt_y: -1000
            })
        );
        let mut out = Vec::new();
        ev.encode_into(&mut out);
        assert_eq!(out, bytes);
    }

    #[test]
    fn touch_roundtrip_and_limits() {
        let ev = InputEvent::touch(&[
            TouchContact { id: 0, state: TOUCH_CONTACT, x: 1, y: 2, pressure: 3 },
            TouchContact { id: 7, state: 0, x: 65535, y: 0, pressure: 0 },
        ]);
        let mut out = Vec::new();
        ev.encode_into(&mut out);
        assert_eq!(out.len(), 2 + 2 * TOUCH_CONTACT_LEN);
        assert_eq!(InputEvent::decode(&out), Some(ev));

        assert_eq!(InputEvent::decode(&[KIND_TOUCH, 11]), None, "too many contacts");
        assert_eq!(InputEvent::decode(&[KIND_TOUCH, 1, 0, 1]), None, "truncated");
        assert_eq!(InputEvent::decode(&[KIND_PEN, 0, 0]), None, "short pen");
        assert_eq!(InputEvent::decode(&[0x7F, 0]), None, "unknown kind");
        assert_eq!(InputEvent::decode(&[]), None);
        assert_eq!(InputEvent::decode(&[KIND_TOUCH, 0]), Some(InputEvent::touch(&[])));
    }
}
