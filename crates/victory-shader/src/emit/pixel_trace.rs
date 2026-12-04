//! `VICTORY_PIXEL_TRACE=x,y[;x,y...]` (a test tool): pixel programs note, at
//! those pixels of whatever target they draw into, every image they sample:
//! which program, which sampling instruction, the view heap slot the image
//! came from and the four values the read gave. The host reads the notes
//! back with the frame they were drawn in (`victory_gpu::pixel_trace`): a
//! one-frame flicker there is then told apart as another slot read, or the
//! same slot reading other values.
//!
//! The notes go to the root UAV `u<SLOT>` in the root view space: word 0
//! counts the notes ever written (they wrap around [`RECORDS`]), word
//! [`FRAME`] is the frame the running list was recorded in (the host writes
//! it at the start of each list), and note `n` is the [`RECORD`] words at
//! [`HEAD`] + (n mod [`RECORDS`]) × [`RECORD`]: frame, program tag, site
//! (instruction number × 16 + the pixel's place in the list), view heap slot
//! (`u32::MAX`: not from the view heap), then the four values' bits.

use std::cell::Cell;
use std::sync::OnceLock;

pub const SLOT: u8 = 251;
pub const FRAME: u32 = 1;
/// The serial of the running list (census: the host logs which submission and
/// heaps round it went with); each slot read as zero keeps the highest.
pub const STAMP: u32 = 2;
pub const HEAD: u32 = 16;
pub const RECORD: u32 = 8;
pub const RECORDS: u32 = 1 << 16;
pub const WORDS: u32 = HEAD + RECORD * RECORDS;

/// The pixels traced, at most 16.
pub fn points() -> &'static [(u32, u32)] {
    static POINTS: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    POINTS.get_or_init(|| {
        crate::envs::var("VICTORY_PIXEL_TRACE")
            .unwrap_or_default()
            .split(';')
            .filter_map(|p| {
                let (x, y) = p.split_once(',')?;
                Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
            })
            .filter(|&(x, y): &(u32, u32)| x < 0x10000 && y < 0x10000)
            .take(16)
            .collect()
    })
}

/// `VICTORY_ZERO_CENSUS=1` (a test tool): at every 8th pixel each way of
/// whatever target they draw, pixel programs mark each view heap slot they
/// sample in one of two bit sets of the frame (frame mod [`SETS`]): the
/// read's red, green and blue all zero, or not. The host reads each frame's
/// sets back a few frames later (`victory_gpu::pixel_trace`): a slot that
/// read colour, then only zero for a frame, then colour again is a black
/// flash, whether or not it is big enough to see.
///
/// Words from [`HEAD`]: set `s` is [`SET_WORDS`] words of "only zero seen"
/// candidates (bit per slot), then [`SET_WORDS`] words of "colour seen".
pub fn census() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::envs::var("VICTORY_ZERO_CENSUS").is_ok_and(|v| v.trim() == "1"))
}

pub const SETS: u32 = 8;
/// Bits for the first 2^20 view heap slots.
pub const SET_WORDS: u32 = 1 << 15;
/// The pixels counted: x and y both multiples of 8.
pub const GRID: u32 = 0x0007_0007;

/// Words of the buffer the host makes.
pub fn words() -> u32 {
    if census() { stamps() + SET_WORDS * 32 } else { WORDS }
}

/// Census: the first of the words, one a slot, holding the highest list
/// serial ([`STAMP`]) that read the slot as zero.
pub const fn stamps() -> u32 {
    HEAD + SETS * 2 * SET_WORDS
}

pub fn enabled() -> bool {
    !points().is_empty() || census()
}

pub fn revision() -> String {
    format!("victory pixel trace 1 {:?} census {} stamps 2", points(), census())
}

thread_local! {
    static CURRENT: Cell<u32> = const { Cell::new(0) };
}

/// The program translated next on this thread: its tag (the first four
/// bytes of its container's digest, as the host names programs).
pub fn set(container: &[u8]) {
    let hash = blake3::hash(container);
    let tag = u32::from_be_bytes(hash.as_bytes()[..4].try_into().unwrap_or_default());
    CURRENT.with(|c| c.set(tag));
}

pub fn current() -> u32 {
    CURRENT.with(Cell::get)
}
