//! `VICTORY_LIST_WATCH=1` (diagnostic, off by default): watches one of the
//! title's own CPU tables, the node table of an allocator whose links the
//! title walks at `+0xad522d` of the main image (issue #57: a loop in its
//! `next` links makes that walk spin for ever, and the title's watchdog then
//! writes to address 0).
//!
//! A thread of ours reads the table every [`PERIOD`] through
//! [`crate::host::read_into`] (lazily bound pages through their pool window,
//! in pieces under 4 KiB: no page made real, none marked touched), keeps the
//! last [`HISTORY`] copies, and checks every node's links both ways. A broken
//! link seen the same in two reads in a row (not a write of the title's
//! caught half done) is told once, with what each node involved held in the
//! copies kept, and every write of ours and every page move that reached the
//! table's pages in that time ([`note`]).
//!
//! The table's place comes from the image's globals at fixed offsets of one
//! build of the title ([`GLOBALS`]); the bytes of the walk ([`WALK`]) are
//! checked first, and another build leaves the watch off.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Offset in the main image of the walk that spins (`cmp r8w, cx` ...
/// `jmp` back).
const WALK_AT: usize = 0xad522d;
const WALK: [u8; 22] = [
    0x66, 0x41, 0x39, 0xc8, 0x73, 0x41, 0x45, 0x0f, 0xb7, 0xc0, 0x4f, 0x8d, 0x04, 0x80, 0x47, 0x0f,
    0xb7, 0x44, 0x87, 0x02, 0xeb, 0xea,
];
/// Offset in the main image of the table's globals: the nodes at `+0x20`,
/// their count at `+0x1c`, the first index of the bucket heads at `+0x2e`.
const GLOBALS: usize = 0x908f000;
const NODE: usize = 20;
const NONE: u16 = 0xffff;
const PERIOD: Duration = Duration::from_millis(20);
const HISTORY: usize = 128;
const EVENTS: usize = 4096;
const PIECE: usize = 4000;
const PAGE: usize = 64 << 10;

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The table's 64 KiB pages, `[LO, HI)`; `HI` 0 while not known.
static LO: AtomicUsize = AtomicUsize::new(0);
static HI: AtomicUsize = AtomicUsize::new(0);
/// The table's own bytes.
static START: AtomicUsize = AtomicUsize::new(0);
static END: AtomicUsize = AtomicUsize::new(0);
static TOLD: AtomicU64 = AtomicU64::new(0);
static EVENTS_SEEN: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static LOG: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

/// What reached the table's pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// [`crate::watch::writing`]: our thread or the kernel is about to write.
    Writing,
    /// [`crate::watch::wrote`]: our copy at submission wrote.
    Wrote,
    /// [`crate::watch::card_wrote`]: shaders wrote in place.
    CardWrote,
    /// [`crate::watch::kernel_writing`]: a kernel write opens.
    KernelWriting,
    /// A read-back's rows copied in.
    ReadBack,
    /// A bottom-of-pipe value, timestamp or query result.
    QueueWrite,
    /// A committed resource's memory zeroed.
    ResourceZero,
    /// [`crate::um::lazy::put`].
    LazyPut,
    /// The page mover moved a page to the card.
    MoveUp,
    /// The page mover moved a page to the PC's memory.
    MoveDown,
    /// A page taken from the processor to watch (no access).
    Retire,
    /// The processor touched a watched page.
    Touched,
}
const KINDS: usize = 12;

#[derive(Clone, Copy)]
struct Event {
    when: Instant,
    kind: Kind,
    at: usize,
    len: usize,
    /// Whether it reached the table's own bytes, not only its pages.
    exact: bool,
    thread: [u8; 24],
}

pub(crate) fn on() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Something of ours reached title memory `[at, at + len)`: kept (and told
/// when it reached the table's bytes) if that is in the table's pages.
#[inline]
pub(crate) fn note(kind: Kind, at: usize, len: usize) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let hi = HI.load(Ordering::Relaxed);
    let end = at.saturating_add(len.max(1));
    if hi == 0 || at >= hi || end <= LO.load(Ordering::Relaxed) {
        return;
    }
    noted(kind, at, len, end);
}

#[cold]
fn noted(kind: Kind, at: usize, len: usize, end: usize) {
    let exact = at < END.load(Ordering::Relaxed) && end > START.load(Ordering::Relaxed);
    let mut thread = [0u8; 24];
    let current = std::thread::current();
    let name = current.name().unwrap_or("?").as_bytes();
    let n = name.len().min(thread.len());
    thread[..n].copy_from_slice(&name[..n]);
    let event = Event {
        when: Instant::now(),
        kind,
        at,
        len,
        exact,
        thread,
    };
    let seen = EVENTS_SEEN[kind as usize].fetch_add(1, Ordering::Relaxed) + 1;
    {
        let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
        if log.len() == EVENTS {
            log.pop_front();
        }
        log.push_back(event);
    }
    let moves = matches!(kind, Kind::MoveUp | Kind::MoveDown | Kind::Retire);
    if (exact || moves) && (seen <= 20 || seen.is_power_of_two()) {
        let start = START.load(Ordering::Relaxed);
        let first = at.saturating_sub(start) / NODE;
        tracing::warn!(
            ?kind,
            at = format_args!("{at:#x}"),
            len,
            exact,
            first_node = if exact { first as i64 } else { -1 },
            thread = name_of(&thread),
            seen,
            "list watch: something of ours reached the watched table's pages"
        );
        if exact && seen <= 4 {
            let trace = std::backtrace::Backtrace::force_capture();
            tracing::warn!("list watch: where that write came from:\n{trace}");
        }
    }
}

fn name_of(thread: &[u8; 24]) -> &str {
    let n = thread.iter().position(|&b| b == 0).unwrap_or(thread.len());
    std::str::from_utf8(&thread[..n]).unwrap_or("?")
}

/// Starts the watch for the main image at `base` if `VICTORY_LIST_WATCH=1`.
pub fn start(base: usize) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if base == 0
        || !std::env::var_os("VICTORY_LIST_WATCH").is_some_and(|v| v == "1")
        || STARTED.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("victory-list-watch".into())
        .spawn(move || run(base));
    if let Err(e) = spawned {
        tracing::warn!(%e, "list watch: no thread");
    }
}

fn read(at: usize, into: &mut [u8]) -> bool {
    let mut done = 0;
    while done < into.len() {
        let n = (into.len() - done).min(PIECE);
        if !crate::host::read_into((at + done) as *const u8, &mut into[done..done + n]) {
            return false;
        }
        done += n;
    }
    true
}

/// The table's place and shape. The two last nodes are the lists' ends,
/// linked on one side only (the title's setup at `+0x5ba9270`): `first`
/// has no `prev`, `last` no `next`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Table {
    nodes: usize,
    count: usize,
    heads: usize,
    last: usize,
    first: usize,
}

fn table(base: usize) -> Option<Table> {
    let mut g = [0u8; 0x40];
    if !read(base + GLOBALS, &mut g) {
        return None;
    }
    let nodes = u64::from_le_bytes(g[0x20..0x28].try_into().ok()?) as usize;
    let count = u32::from_le_bytes(g[0x1c..0x20].try_into().ok()?) as usize;
    let heads = u16::from_le_bytes(g[0x2e..0x30].try_into().ok()?) as usize;
    let last = u16::from_le_bytes(g[0x30..0x32].try_into().ok()?) as usize;
    let first = u16::from_le_bytes(g[0x32..0x34].try_into().ok()?) as usize;
    (nodes != 0 && (4..=0xffff).contains(&count) && heads < count).then_some(Table {
        nodes,
        count,
        heads,
        last,
        first,
    })
}

fn link(bytes: &[u8], index: usize, field: usize) -> u16 {
    let at = index * NODE + field;
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

/// A link that does not come back: `node`'s link at `field` names `to`,
/// whose link the other way does not name `node` (or `to` is no node).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Broken {
    /// `next` (+2) of the address-order list.
    Next,
    /// `prev` (+0) of the address-order list.
    Prev,
    /// `next` (+6) of the bucket list.
    BucketNext,
    /// `prev` (+4) of the bucket list.
    BucketPrev,
    /// One of the address-order pair is none, the other not.
    Half,
    /// One of the bucket pair is none, the other not.
    BucketHalf,
    /// The walk the title spins in: `next` links among the nodes below the
    /// heads come round to a node again.
    Loop,
}

fn check(bytes: &[u8], t: Table, out: &mut Vec<(Broken, usize, usize)>) {
    out.clear();
    for (prev, next, broken_prev, broken_next, half) in [
        (0, 2, Broken::Prev, Broken::Next, Broken::Half),
        (
            4,
            6,
            Broken::BucketPrev,
            Broken::BucketNext,
            Broken::BucketHalf,
        ),
    ] {
        for i in 0..t.count {
            let (p, n) = (link(bytes, i, prev), link(bytes, i, next));
            if p == NONE && n == NONE {
                continue;
            }
            // The lists' ends: `first` without `prev`, `last` without `next`.
            let end = (i == t.first && p == NONE) || (i == t.last && n == NONE);
            if (p == NONE) != (n == NONE) && !end {
                out.push((half, i, if p == NONE { n } else { p } as usize));
                continue;
            }
            let (p, n) = (p as usize, n as usize);
            if n != NONE as usize && (n >= t.count || link(bytes, n, prev) as usize != i) {
                out.push((broken_next, i, n));
            }
            if p != NONE as usize && (p >= t.count || link(bytes, p, next) as usize != i) {
                out.push((broken_prev, i, p));
            }
        }
    }
    // The title's walk: from a node, `next` while below the heads.
    let mut stamp = vec![0u32; t.heads];
    for (round, first) in (1u32..).zip(0..t.heads) {
        if stamp[first] != 0 {
            continue;
        }
        let mut at = first;
        loop {
            if stamp[at] == round {
                out.push((Broken::Loop, first, at));
                break;
            }
            if stamp[at] != 0 {
                break;
            }
            stamp[at] = round;
            let n = link(bytes, at, 2) as usize;
            if n >= t.heads {
                break;
            }
            at = n;
        }
    }
}

fn node(bytes: &[u8], index: usize) -> Option<[u8; NODE]> {
    bytes.get(index * NODE..(index + 1) * NODE)?.try_into().ok()
}

fn show(n: &[u8; NODE]) -> String {
    let w = |o: usize| u16::from_le_bytes([n[o], n[o + 1]]);
    let d = |o: usize| u32::from_le_bytes(n[o..o + 4].try_into().unwrap_or([0; 4]));
    format!(
        "prev {:#06x} next {:#06x} bprev {:#06x} bnext {:#06x} start {:#010x} size {:#010x} tail {:#06x}",
        w(0),
        w(2),
        w(4),
        w(6),
        d(8),
        d(12),
        w(16)
    )
}

fn run(base: usize) {
    let mut walk = [0u8; WALK.len()];
    if !read(base + WALK_AT, &mut walk) || walk != WALK {
        tracing::warn!(
            base = format_args!("{base:#x}"),
            "list watch: the main image is not the build this watch knows (the walk's bytes differ); off"
        );
        return;
    }
    ACTIVE.store(true, Ordering::Release);
    tracing::info!(
        base = format_args!("{base:#x}"),
        every_ms = PERIOD.as_millis() as u64,
        "list watch: on, waiting for the table"
    );
    let mut known: Option<Table> = None;
    let mut history: VecDeque<(Instant, Vec<u8>)> = VecDeque::with_capacity(HISTORY);
    let mut found = Vec::new();
    let mut last: HashMap<(Broken, usize), ([u8; NODE], [u8; NODE])> = HashMap::new();
    let mut now_seen: HashMap<(Broken, usize), ([u8; NODE], [u8; NODE])> = HashMap::new();
    let mut told: HashMap<(Broken, usize), [u8; NODE]> = HashMap::new();
    let (mut reads, mut failed, mut flickers) = (0u64, 0u64, 0u64);
    let mut status = Instant::now();
    loop {
        std::thread::sleep(PERIOD);
        let Some(t) = table(base) else {
            continue;
        };
        if known != Some(t) {
            let end = t.nodes + t.count * NODE;
            START.store(t.nodes, Ordering::Relaxed);
            END.store(end, Ordering::Relaxed);
            LO.store(t.nodes & !(PAGE - 1), Ordering::Relaxed);
            HI.store(end.next_multiple_of(PAGE), Ordering::Release);
            let pages: Vec<String> = (t.nodes / PAGE..end.div_ceil(PAGE))
                .map(|p| page_state(p * PAGE))
                .collect();
            tracing::info!(
                nodes = format_args!("{:#x}", t.nodes),
                count = t.count,
                heads = t.heads,
                bytes = t.count * NODE,
                pages = ?pages,
                "list watch: the table"
            );
            known = Some(t);
            history.clear();
            last.clear();
            told.clear();
        }
        let mut bytes = match history.len() {
            HISTORY => history.pop_front().map(|(_, b)| b).unwrap_or_default(),
            _ => Vec::new(),
        };
        bytes.resize(t.count * NODE, 0);
        reads += 1;
        if !read(t.nodes, &mut bytes) {
            failed += 1;
            continue;
        }
        let read_at = Instant::now();
        check(&bytes, t, &mut found);
        now_seen.clear();
        for &(broken, i, j) in &found {
            let (Some(a), b) = (node(&bytes, i), node(&bytes, j).unwrap_or([0; NODE])) else {
                continue;
            };
            now_seen.insert((broken, i), (a, b));
        }
        for (&key, &(a, b)) in &now_seen {
            if last.get(&key) != Some(&(a, b)) {
                continue;
            }
            if told.get(&key) == Some(&a) {
                continue;
            }
            told.insert(key, a);
            let j = found
                .iter()
                .find(|f| (f.0, f.1) == key)
                .map_or(usize::MAX, |f| f.2);
            history.push_back((read_at, bytes.clone()));
            tell(t, key.0, key.1, j, &history, read_at);
            history.pop_back();
        }
        // Seen once and gone at the next read: a write of the title's caught
        // half done.
        flickers += last.keys().filter(|k| !now_seen.contains_key(k)).count() as u64;
        told.retain(|key, _| now_seen.contains_key(key));
        std::mem::swap(&mut last, &mut now_seen);
        history.push_back((read_at, bytes));
        if status.elapsed() >= Duration::from_secs(60) {
            status = Instant::now();
            let seen: Vec<String> = EVENTS_SEEN
                .iter()
                .enumerate()
                .filter(|(_, n)| n.load(Ordering::Relaxed) != 0)
                .map(|(k, n)| format!("{}={}", KIND_NAMES[k], n.load(Ordering::Relaxed)))
                .collect();
            tracing::info!(
                reads,
                failed,
                broken_now = last.len(),
                told = TOLD.load(Ordering::Relaxed),
                flickers,
                events = ?seen,
                "list watch: still watching"
            );
        }
    }
}

const KIND_NAMES: [&str; KINDS] = [
    "writing",
    "wrote",
    "card_wrote",
    "kernel_writing",
    "read_back",
    "queue_write",
    "resource_zero",
    "lazy_put",
    "move_up",
    "move_down",
    "retire",
    "touched",
];

fn page_state(at: usize) -> String {
    format!(
        "{at:#x}: lazy {:?}, {}",
        crate::um::lazy::state(at),
        crate::um::residency::describe(at)
    )
}

fn tell(
    t: Table,
    broken: Broken,
    i: usize,
    j: usize,
    history: &VecDeque<(Instant, Vec<u8>)>,
    now: Instant,
) {
    TOLD.fetch_add(1, Ordering::Relaxed);
    let at = t.nodes + i * NODE;
    tracing::warn!(
        ?broken,
        node = i,
        names = j,
        at = format_args!("{at:#x}"),
        page = page_state(at & !(PAGE - 1)),
        "list watch: a broken link in the title's table, the same in two reads in a row"
    );
    // What the nodes involved held over the copies kept: each change once.
    for index in [i, j] {
        if index >= t.count {
            continue;
        }
        let mut was: Option<[u8; NODE]> = None;
        let mut lines = Vec::new();
        for (when, bytes) in history {
            let Some(n) = node(bytes, index) else {
                continue;
            };
            if was != Some(n) {
                lines.push(format!(
                    "  -{:>5} ms: {}",
                    now.saturating_duration_since(*when).as_millis(),
                    show(&n)
                ));
                was = Some(n);
            }
        }
        tracing::warn!(
            node = index,
            at = format_args!("{:#x}", t.nodes + index * NODE),
            "list watch: node {index} over the last {} reads:\n{}",
            history.len(),
            lines.join("\n")
        );
    }
    // What reached the pages meanwhile.
    let since = history.front().map_or(now, |h| h.0);
    let log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let lines: Vec<String> = log
        .iter()
        .filter(|e| e.when >= since)
        .map(|e| {
            let nodes = if e.exact {
                let first = e.at.saturating_sub(t.nodes) / NODE;
                let last = (e.at + e.len.max(1) - 1).saturating_sub(t.nodes) / NODE;
                format!(" nodes {first}..={last}")
            } else {
                String::new()
            };
            format!(
                "  -{:>5} ms: {:?} {:#x}+{:#x}{} ({})",
                now.saturating_duration_since(e.when).as_millis(),
                e.kind,
                e.at,
                e.len,
                nodes,
                name_of(&e.thread)
            )
        })
        .collect();
    tracing::warn!(
        "list watch: {} things of ours reached the table's pages in that time:\n{}",
        lines.len(),
        lines.join("\n")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(bytes: &mut [u8], i: usize, links: [u16; 4]) {
        for (k, l) in links.iter().enumerate() {
            bytes[i * NODE + k * 2..i * NODE + k * 2 + 2].copy_from_slice(&l.to_le_bytes());
        }
    }

    fn table(count: usize, heads: usize) -> (Table, Vec<u8>) {
        let t = Table {
            nodes: 0x1000,
            count,
            heads,
            last: count - 2,
            first: count - 1,
        };
        let mut bytes = vec![0u8; count * NODE];
        for i in 0..count {
            put(&mut bytes, i, [NONE; 4]);
        }
        (t, bytes)
    }

    #[test]
    fn a_whole_ring_is_not_broken() {
        // 0 -> 1 -> 2 (a head) -> 0, both ways.
        let (t, mut bytes) = table(4, 2);
        put(&mut bytes, 0, [2, 1, NONE, NONE]);
        put(&mut bytes, 1, [0, 2, NONE, NONE]);
        put(&mut bytes, 2, [1, 0, NONE, NONE]);
        let mut out = Vec::new();
        check(&bytes, t, &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_link_that_does_not_come_back_is_found() {
        let (t, mut bytes) = table(4, 2);
        put(&mut bytes, 0, [2, 1, NONE, NONE]);
        put(&mut bytes, 1, [2, 2, NONE, NONE]);
        put(&mut bytes, 2, [1, 0, NONE, NONE]);
        let mut out = Vec::new();
        check(&bytes, t, &mut out);
        assert!(out.contains(&(Broken::Prev, 1, 2)), "{out:?}");
    }

    #[test]
    fn the_titles_endless_walk_is_found() {
        // 0 -> 1 -> 0 below the heads (2): the walk never reaches a head.
        let (t, mut bytes) = table(4, 2);
        put(&mut bytes, 0, [1, 1, NONE, NONE]);
        put(&mut bytes, 1, [0, 0, NONE, NONE]);
        let mut out = Vec::new();
        check(&bytes, t, &mut out);
        assert!(out.iter().any(|f| f.0 == Broken::Loop), "{out:?}");
    }

    #[test]
    fn the_lists_ends_as_the_title_sets_them_up_are_not_broken() {
        // The title's setup: first (5) -> head (2) -> last (4), the ends
        // linked on one side only, in both lists.
        let (t, mut bytes) = table(6, 2);
        put(&mut bytes, 5, [NONE, 2, NONE, 2]);
        put(&mut bytes, 2, [5, 4, 5, 4]);
        put(&mut bytes, 4, [2, NONE, 2, NONE]);
        let mut out = Vec::new();
        check(&bytes, t, &mut out);
        assert!(out.is_empty(), "{out:?}");
        // Any other node half linked still counts.
        put(&mut bytes, 0, [NONE, 1, NONE, NONE]);
        check(&bytes, t, &mut out);
        assert!(out.contains(&(Broken::Half, 0, 1)), "{out:?}");
    }

    #[test]
    fn the_walk_bytes_are_the_ones_dumped() {
        assert_eq!(WALK[..4], [0x66, 0x41, 0x39, 0xc8]);
        assert_eq!(WALK[WALK.len() - 2..], [0xeb, 0xea]);
    }
}
