//! A Phoenix mark price update, as the engine's one event type.

use det::Recordable;

#[derive(Clone, Debug, PartialEq)]
pub struct MarkTick {
    pub symbol: String,
    pub slot: u64,
    pub slot_index: u32,
    pub mark_price: f64,
}

/// Fixed layout so a mark replays bit for bit: slot (u64 LE), slot index (u32 LE), mark price
/// (f64 bits, LE), then the symbol as UTF-8.
impl Recordable for MarkTick {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(20 + self.symbol.len());
        bytes.extend(self.slot.to_le_bytes());
        bytes.extend(self.slot_index.to_le_bytes());
        bytes.extend(self.mark_price.to_bits().to_le_bytes());
        bytes.extend(self.symbol.as_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            slot: u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?),
            slot_index: u32::from_le_bytes(bytes.get(8..12)?.try_into().ok()?),
            mark_price: f64::from_bits(u64::from_le_bytes(bytes.get(12..20)?.try_into().ok()?)),
            symbol: String::from_utf8(bytes.get(20..)?.to_vec()).ok()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tick_round_trips_bit_for_bit() {
        let tick = MarkTick {
            symbol: "SOL".into(),
            slot: 473_287_563,
            slot_index: 7,
            mark_price: 0.1 + 0.2,
        };
        let bytes = tick.encode();
        assert_eq!(bytes.len(), 23);
        assert_eq!(MarkTick::decode(&bytes), Some(tick));
    }

    #[test]
    fn short_bytes_dont_decode() {
        assert_eq!(MarkTick::decode(&[0; 19]), None);
    }
}
