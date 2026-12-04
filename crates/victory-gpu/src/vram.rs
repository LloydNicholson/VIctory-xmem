//! The card's memory as both of its users see it. Host copies of textures
//! are let go by the process's whole use of the card
//! ([`crate::host::vram_keep`]), and title memory on the card counts in
//! that use: given 3.5 GB more of it (a trial on a 12 GB card, issue #119),
//! the title ran 10 % faster and copies idle for a second went, so textures
//! came back blurred or not at all. The texture side says here what it
//! compares, and both users are counted for the `vram` line.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// What the texture side compares with [`crate::host::keep_line`], in
/// bytes: the budget, the process's use of the card, what of it is coming
/// back (texture blocks being emptied) and what is kept for render targets
/// ([`crate::resource::targets_room_kept`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Side {
    pub(crate) budget: u64,
    pub(crate) used: u64,
    pub(crate) coming_back: u64,
    pub(crate) kept: u64,
}

impl Side {
    /// As [`crate::host::vram_plan`] compares it: what is in use and stays,
    /// with what is kept for render targets.
    pub(crate) fn value(&self) -> u64 {
        self.used.saturating_sub(self.coming_back) + self.kept
    }
}

/// Which band of [`crate::host::vram_keep`] `value` falls in
/// ([`crate::host::keep_band`]): 0 keeps idle copies for ten minutes; 1, 2
/// and 3 let them go sooner. Without a budget, 0.
pub(crate) fn band(budget: u64, value: u64) -> u8 {
    crate::host::keep_band(budget, value)
}

/// [`Side`] at the texture side's last look (before every submission, in
/// `resource::let_go_idle`) and when, by [`crate::host::now_ms`] (at least
/// 1). Its fields are stored one by one: a reader may get two looks mixed,
/// a few MB apart.
static SIDE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// A look older than this is none: the texture side does not look while
/// nothing is submitted (menus, loading).
const FRESH_MS: u64 = 2_000;

pub(crate) fn seen(side: Side) {
    SIDE[0].store(side.budget, Relaxed);
    SIDE[1].store(side.used, Relaxed);
    SIDE[2].store(side.coming_back, Relaxed);
    SIDE[3].store(side.kept, Relaxed);
    SIDE[4].store(crate::host::now_ms().max(1), Relaxed);
}

/// The texture side's last look, if it is recent.
pub(crate) fn side() -> Option<Side> {
    fresh(SIDE[4].load(Relaxed), crate::host::now_ms()).then(|| Side {
        budget: SIDE[0].load(Relaxed),
        used: SIDE[1].load(Relaxed),
        coming_back: SIDE[2].load(Relaxed),
        kept: SIDE[3].load(Relaxed),
    })
}

fn fresh(at_ms: u64, now_ms: u64) -> bool {
    at_ms != 0 && now_ms.saturating_sub(at_ms) <= FRESH_MS
}

/// A host copy made again this soon after it was let go was let go for
/// nothing: the camera turned back, or the texture never left the scene.
pub(crate) const REMADE_WITHIN_MS: u64 = 5_000;

/// Whether a copy made at `now_ms` comes [`REMADE_WITHIN_MS`] or less after
/// it was let go at `let_go_ms` (0: never let go).
pub(crate) fn remade_soon(let_go_ms: u64, now_ms: u64) -> bool {
    let_go_ms != 0 && now_ms.saturating_sub(let_go_ms) <= REMADE_WITHIN_MS
}

/// Host copies made again [`REMADE_WITHIN_MS`] or less after they were let
/// go, and their bytes, since the start.
pub(crate) static REMADE_SOON: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Slots the texture pass found due whose texture's host copy was let go
/// and is not made again yet: the frame reads nothing there until it is.
pub(crate) static SLOTS_AFTER_LET_GO: AtomicU64 = AtomicU64::new(0);

/// Textures whose host copy was let go at least once.
pub(crate) static TEXTURES_LET_GO: AtomicU64 = AtomicU64::new(0);

/// Since the start, slice 2b: host copies made with only their first page's
/// levels for textures whose copy was let go, their bytes, those of them
/// grown whole, and those that waited for room to grow.
pub(crate) static SMALL_FIRST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Such copies that something still holds (the texture, a list, a slot): the
/// textures shown with fewer levels than the title's, at most.
pub(crate) static SMALL_HELD: AtomicU64 = AtomicU64::new(0);

/// `VICTORY_SMALL_FIRST=1`: a texture whose host copy was let go comes back
/// with only its first page's levels at first (a few KiB to upload; shown
/// blurred instead of not at all), then grows whole.
pub(crate) fn small_first() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SMALL_FIRST"))
}

/// `VICTORY_SMALL_BACKLOG=1`: while the texture pass has a backlog (a
/// scene's first minutes: thousands of slots due, black surfaces until the
/// per-frame upload budget reaches them), a texture getting its first host
/// copy gets only its first page's levels, as [`small_first`] does for those
/// let go: a few KiB each, so many more slots show (blurred) a frame. They
/// grow whole once the backlog has drained; the small copy is shown until
/// the whole one is filled.
pub(crate) fn small_backlog() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SMALL_BACKLOG"))
}

/// Due slots from which a pass is behind, and from which it still is once
/// behind (apart, so it does not flip every frame). The pass runs for each
/// view heap, several a frame: the backlog ends only when none found as many
/// for [`BACKLOG_HOLD_MS`].
const BACKLOG_ON: usize = 1024;
const BACKLOG_OFF: usize = 256;
const BACKLOG_HOLD_MS: u64 = 500;

static BACKLOG: AtomicBool = AtomicBool::new(false);
/// When a pass last found the backlog's mark of slots due.
static BACKLOG_HIGH_MS: AtomicU64 = AtomicU64::new(0);

/// Since the start: host copies made small for a backlog.
pub(crate) static BACKLOG_SMALL: AtomicU64 = AtomicU64::new(0);

/// Whether the texture pass is behind ([`small_backlog`] on).
pub(crate) fn backlog() -> bool {
    #[cfg(test)]
    if let Some(on) = BACKLOG_IN_TEST.get() {
        return on;
    }
    BACKLOG.load(Relaxed)
}

#[cfg(test)]
thread_local! {
    /// A test's own backlog, apart from the other tests' threads.
    pub(crate) static BACKLOG_IN_TEST: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// A texture pass found `due` slots due. Returns true when that ends a
/// backlog: the copies made small for it may grow now.
pub(crate) fn backlog_due(due: usize) -> bool {
    if !small_backlog() {
        return false;
    }
    let now = crate::host::now_ms();
    let (on, high, ended) = backlog_next(
        BACKLOG.load(Relaxed),
        BACKLOG_HIGH_MS.load(Relaxed),
        due,
        now,
    );
    BACKLOG_HIGH_MS.store(high, Relaxed);
    BACKLOG.store(on, Relaxed);
    ended
}

/// The backlog after a pass found `due` slots due at `now`, it being `was`
/// with its mark last found at `high`: whether it is on, when the mark was
/// last found, and whether it ended.
fn backlog_next(was: bool, high: u64, due: usize, now: u64) -> (bool, u64, bool) {
    if due >= if was { BACKLOG_OFF } else { BACKLOG_ON } {
        return (true, now, false);
    }
    if was && now.saturating_sub(high) >= BACKLOG_HOLD_MS {
        return (false, high, true);
    }
    (was, high, false)
}

/// Since the start, with `VICTORY_SMALL_FIRST`: host copies let go whose
/// texture comes back small first, and those whose texture cannot (not
/// placed, one level, layers). Without the switch nothing is counted: the
/// layout it takes costs on the thread that lets copies go.
pub(crate) static SMALL_LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The card's room for title memory at the last paging pass.
pub(crate) static ROOM_NOW: AtomicU64 = AtomicU64::new(0);

/// Whether the last paging pass found the card pressed (too little free, or
/// title memory past its room).
pub(crate) static PRESSED: AtomicBool = AtomicBool::new(false);

/// `now` less what `last` held, which becomes `now`.
fn since(last: &AtomicU64, now: u64) -> u64 {
    now.saturating_sub(last.swap(now, Relaxed))
}

/// The `vram` line, every 5 s after the frame line: how the card's memory
/// is shared between title memory and host copies of textures, and what the
/// copies lost for it since the last line. MB, or counts; `-1`: the texture
/// side has not looked lately.
pub(crate) fn line() {
    static LAST: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
    let mb = |bytes: u64| bytes >> 20;
    let [budget, used, ..] = crate::host::host()
        .and_then(|h| h.video_memory())
        .unwrap_or_default();
    let (held_back, free) = crate::um::residency::held_back_and_free();
    let [live, fixed, _] = crate::um::on_card();
    let copies = crate::resource::KINDS[1].load(Relaxed);
    // Render targets and the other host textures the title does not fill.
    let targets = crate::resource::HOST_TEXTURES[1]
        .load(Relaxed)
        .saturating_sub(copies);
    let block_free = crate::pool::texture_room();
    let [texture_side_mb, band_now, kept_mb] = side().map_or([-1; 3], |s| {
        [
            mb(s.value()) as i64,
            i64::from(band(s.budget, s.value())),
            mb(s.kept) as i64,
        ]
    });
    let kinds = &crate::resource::KINDS;
    let now = [
        kinds[2].load(Relaxed),
        kinds[3].load(Relaxed),
        REMADE_SOON[0].load(Relaxed),
        REMADE_SOON[1].load(Relaxed),
        SLOTS_AFTER_LET_GO.load(Relaxed),
        crate::draw::HEAP_TEXTURES_AWAY.load(Relaxed),
        crate::draw::HEAP_TEXTURES_FULL.load(Relaxed),
        SMALL_LET_GO[0].load(Relaxed),
        SMALL_LET_GO[1].load(Relaxed),
        SMALL_FIRST[0].load(Relaxed),
        SMALL_FIRST[1].load(Relaxed),
        SMALL_FIRST[2].load(Relaxed),
        SMALL_FIRST[3].load(Relaxed),
    ];
    let [
        let_go,
        let_go_bytes,
        remade,
        remade_bytes,
        slots,
        streamed_out,
        refused,
        small_eligible,
        small_ineligible,
        small_first,
        small_first_bytes,
        small_grown,
        small_parked,
    ] = std::array::from_fn(|i| since(&LAST[i], now[i]));
    let textures_let_go = TEXTURES_LET_GO.load(Relaxed);
    tracing::info!(
        target: "stats",
        budget_mb = mb(budget),
        used_mb = mb(used),
        free_mb = mb(free),
        texture_side_mb,
        band = band_now,
        kept_mb,
        title_movable_mb = mb(live.saturating_sub(fixed)),
        title_fixed_mb = mb(fixed),
        title_room_mb = mb(ROOM_NOW.load(Relaxed)),
        held_back,
        pressed = u8::from(PRESSED.load(Relaxed)),
        copies_mb = mb(copies),
        idle_copies_mb = mb(crate::resource::LET_GO_FOR[4].load(Relaxed)),
        targets_mb = mb(targets),
        block_free_mb = mb(block_free),
        others_mb = mb(used
            .saturating_sub(copies)
            .saturating_sub(live)
            .saturating_sub(targets)
            .saturating_sub(block_free)),
        let_go,
        let_go_mb = mb(let_go_bytes),
        remade_soon = remade,
        remade_soon_mb = mb(remade_bytes),
        slots_after_let_go = slots,
        textures_let_go,
        small_eligible,
        small_ineligible,
        small_first,
        small_first_mb = mb(small_first_bytes),
        small_grown,
        small_parked,
        small_held = SMALL_HELD.load(Relaxed),
        backlog = u8::from(backlog()),
        backlog_small = BACKLOG_SMALL.load(Relaxed),
        streamed_out,
        refused_passes = refused,
        "vram"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: u64 = 1 << 20;
    const G: u64 = 1 << 30;

    #[test]
    fn backlog_starts_high_and_ends_after_a_quiet_hold() {
        // Off until a pass finds the high mark.
        assert_eq!(
            backlog_next(false, 0, BACKLOG_ON - 1, 1_000),
            (false, 0, false)
        );
        assert_eq!(
            backlog_next(false, 0, BACKLOG_ON, 1_000),
            (true, 1_000, false)
        );
        // Once on, the low mark keeps it on.
        assert_eq!(
            backlog_next(true, 1_000, BACKLOG_OFF, 1_100),
            (true, 1_100, false)
        );
        // A heap with few slots due does not end it within the hold.
        assert_eq!(backlog_next(true, 1_100, 3, 1_200), (true, 1_100, false));
        // Quiet for the whole hold: it ends, once.
        let end = 1_100 + BACKLOG_HOLD_MS;
        assert_eq!(backlog_next(true, 1_100, 3, end), (false, 1_100, true));
        assert_eq!(
            backlog_next(false, 1_100, 3, end + 1),
            (false, 1_100, false)
        );
    }

    #[test]
    fn side_value_is_what_vram_plan_compares() {
        let side = Side {
            budget: 11_452 * M,
            used: 8_000 * M,
            coming_back: 300 * M,
            kept: 500 * M,
        };
        assert_eq!(side.value(), 8_200 * M);
        assert_eq!(
            Side {
                coming_back: 9_000 * M,
                ..side
            }
            .value(),
            500 * M
        );
    }

    #[test]
    fn bands_follow_vram_keep() {
        assert_eq!(band(100 * G, 79 * G), 0);
        assert_eq!(band(100 * G, 82 * G), 1);
        assert_eq!(band(100 * G, 88 * G), 2);
        assert_eq!(band(100 * G, 95 * G), 3);
        assert_eq!(band(0, 7), 0);
    }

    #[test]
    fn an_old_look_is_no_look() {
        assert!(!fresh(0, 5));
        assert!(fresh(1_000, 3_000));
        assert!(!fresh(1_000, 3_001));
    }

    #[test]
    fn since_the_last_line_counts_once() {
        let last = AtomicU64::new(0);
        assert_eq!(since(&last, 10), 10);
        assert_eq!(since(&last, 25), 15);
        assert_eq!(since(&last, 25), 0);
    }

    #[test]
    fn remade_soon_is_within_five_seconds() {
        assert!(!remade_soon(0, 10_000));
        assert!(remade_soon(1_000, 6_000));
        assert!(!remade_soon(1_000, 6_001));
    }
}
