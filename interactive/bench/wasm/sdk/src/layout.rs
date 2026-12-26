//! Version 1 offsets, in bytes relative to reserve()'s return value.
//! Shared by the Rust guest and host. Changing a constant needs a new ABI name.
pub const MAX_ROWS: usize = 8192;
pub const SECOND: usize = MAX_ROWS * 8;
pub const FLAGS: usize = MAX_ROWS * 4;
pub const PAYLOAD: usize = FLAGS + MAX_ROWS;

// f64_frame_v1 leaves room immediately before the first column for a
// single dense float CORGIAR2 frame. Both float columns move by this amount.
pub const FRAME: usize = 32;
