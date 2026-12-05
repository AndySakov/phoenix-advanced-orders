//! `omnimarket.det.v1.InputRecord`, derived by hand so the build needs no protobuf compiler.
//! Field numbers and types match `proto/omnimarket/det/v1/input_record.proto` in OmniMarket,
//! so log files written by either decode in both.

#[derive(Clone, PartialEq, prost::Message)]
pub struct InputRecord {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(enumeration = "InputSource", tag = "2")]
    pub source: i32,
    #[prost(uint64, tag = "3")]
    pub arrived_unix_nanos: u64,
    #[prost(bytes = "vec", tag = "4")]
    pub payload: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum InputSource {
    Unspecified = 0,
    Clock = 1,
    Rng = 2,
    Event = 3,
    Rpc = 4,
    Config = 5,
    Logs = 6,
}
