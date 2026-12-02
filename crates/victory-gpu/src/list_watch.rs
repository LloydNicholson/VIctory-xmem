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
    IMAGE.store(base, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name("victory-list-watch".into())
        .spawn(move || run(base));
    if let Err(e) = spawned {
        tracing::warn!(%e, "list watch: no thread");
    }
}

/// The title's waits, checked while the watch is asked for. The title's
/// recursive lock (acquired at `+0x4b40` of the main image) gives a waiter
/// the lock as soon as its `WaitForSingleObject(semaphore, INFINITE)` (at
/// `+0x569f0`) returns, whatever it returned: a wait that comes back early
/// (a handle closed or not a semaphore) lets two threads in, which is what
/// the table's links show when it breaks (one node put at a list's head
/// twice). Every wait of no timeout that does not end with its object
/// signalled is told, with the thread and where in the image it was called.
pub fn import(name: &str, address: usize) -> usize {
    if !wanted() {
        return address;
    }
    let (which, ours) = match name {
        "WaitForSingleObject" => (0, wait as *const () as usize),
        "WaitForSingleObjectEx" => (1, wait_ex as *const () as usize),
        "ReleaseSemaphore" => (2, release as *const () as usize),
        _ => return address,
    };
    REAL_WAITS[which].store(address, Ordering::Relaxed);
    ours
}

fn wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| std::env::var_os("VICTORY_LIST_WATCH").is_some_and(|v| v == "1"))
}

static REAL_WAITS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static IMAGE: AtomicUsize = AtomicUsize::new(0);
static ODD_WAITS: AtomicU64 = AtomicU64::new(0);
static FAILED_RELEASES: AtomicU64 = AtomicU64::new(0);
const INFINITE: u32 = u32::MAX;
const WAIT_IO_COMPLETION: u32 = 0xc0;

unsafe extern "system" fn wait(object: *mut std::ffi::c_void, ms: u32) -> u32 {
    let real: unsafe extern "system" fn(*mut std::ffi::c_void, u32) -> u32 =
        // SAFETY: the system's function, stored before the title could call it.
        unsafe { std::mem::transmute(REAL_WAITS[0].load(Ordering::Relaxed)) };
    // SAFETY: the title's own call.
    let result = unsafe { real(object, ms) };
    if ms == INFINITE && result != 0 {
        odd_wait("WaitForSingleObject", object as usize, result, false);
    }
    result
}

unsafe extern "system" fn wait_ex(object: *mut std::ffi::c_void, ms: u32, alertable: i32) -> u32 {
    let real: unsafe extern "system" fn(*mut std::ffi::c_void, u32, i32) -> u32 =
        // SAFETY: as in `wait`.
        unsafe { std::mem::transmute(REAL_WAITS[1].load(Ordering::Relaxed)) };
    // SAFETY: the title's own call.
    let result = unsafe { real(object, ms, alertable) };
    if ms == INFINITE && result != 0 && !(alertable != 0 && result == WAIT_IO_COMPLETION) {
        odd_wait("WaitForSingleObjectEx", object as usize, result, alertable != 0);
    }
    result
}

unsafe extern "system" fn release(object: *mut std::ffi::c_void, count: i32, before: *mut i32) -> i32 {
    let real: unsafe extern "system" fn(*mut std::ffi::c_void, i32, *mut i32) -> i32 =
        // SAFETY: as in `wait`.
        unsafe { std::mem::transmute(REAL_WAITS[2].load(Ordering::Relaxed)) };
    // SAFETY: the title's own call.
    let done = unsafe { real(object, count, before) };
    if done == 0 {
        // SAFETY: a plain query of this thread's own.
        let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        let seen = FAILED_RELEASES.fetch_add(1, Ordering::Relaxed) + 1;
        if seen <= 20 || seen.is_power_of_two() {
            let callers = callers();
            tracing::warn!(
                object = format_args!("{:#x}", object as usize),
                count,
                error,
                thread = current_thread(),
                callers = %callers,
                seen,
                "list watch: a ReleaseSemaphore of the title's failed"
            );
        }
        // SAFETY: as above; what the title may ask about stays.
        unsafe { windows_sys::Win32::Foundation::SetLastError(error) };
    }
    done
}

#[cold]
fn odd_wait(name: &str, object: usize, result: u32, alertable: bool) {
    // SAFETY: a plain query of this thread's own.
    let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    let seen = ODD_WAITS.fetch_add(1, Ordering::Relaxed) + 1;
    if seen <= 50 || seen.is_power_of_two() {
        let callers = callers();
        tracing::warn!(
            name,
            object = format_args!("{object:#x}"),
            result = format_args!("{result:#x}"),
            error,
            alertable,
            thread = current_thread(),
            callers = %callers,
            seen,
            "list watch: a wait of the title's with no timeout ended without its object signalled"
        );
    }
    // SAFETY: as above; what the title may ask about stays.
    unsafe { windows_sys::Win32::Foundation::SetLastError(error) };
}

fn current_thread() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

/// The calls above this one, as `+offset` in the main image where they are
/// in it.
fn callers() -> String {
    let mut frames = [std::ptr::null_mut(); 8];
    // SAFETY: `frames` holds as many as asked for.
    let n = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            2,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    let base = IMAGE.load(Ordering::Relaxed);
    frames[..n]
        .iter()
        .map(|&f| {
            let f = f as usize;
            if base != 0 && (base..base + (256 << 20)).contains(&f) {
                format!("+{:#x}", f - base)
            } else {
                format!("{f:#x}")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The allocator's resize of an owner's ranges (`+0xbc0380` of the main
/// image), checked while the watch is asked for: whether two threads are
/// ever inside it for one owner at once (issue #57). The resize frees the
/// owner's range and takes a new one, each under the allocator's lock but not
/// both under one, and the taking links the owner's own node in without
/// looking whether it is linked already; its caller, the job at `+0x82c960`,
/// has let go of the object's own lock (`+0x160`) by then. Two threads in it
/// for one owner would both free (the second finding nothing) and both take:
/// the owner's node linked in twice, what the table shows when it breaks.
///
/// An owner is named twice: the record at `object + 0x54` (whose node the
/// second taking, `+0xbc0670`, links) and the one at `owner + 4` (the first,
/// `+0xbc0530`), `-1` for none. Each thread inside holds a slot per record;
/// another thread's slot with the same record, seen on the way in or out,
/// is told. The call at `+0x82cd41` comes here through
/// `victory_loader::call_hook::RESIZE`.
///
/// Seen so (run of 2026-12-02 19:42): two pairs of threads in it for owners
/// 326 and 328 at once, and within 30 ms the table's links broken at exactly
/// nodes 326 and 328, a loop, the hang. So unless `VICTORY_RESIZE_SERIAL=0`
/// the hook also makes a thread wait while another is in the resize for the
/// same owner ([`one_at_a_time`]): two resizes one after the other, as the
/// title's code takes for granted, and owners of their own still in parallel.
/// `base` is the main image's.
pub fn resize_hook(base: usize, real: usize) -> Option<usize> {
    if !wanted() && !serial() {
        return None;
    }
    REAL_RESIZE.store(real, Ordering::Relaxed);
    RESIZE_BASE.store(base, Ordering::Relaxed);
    Some(resize as *const () as usize)
}

/// Whether resizes for one owner wait for each other (`VICTORY_RESIZE_SERIAL`,
/// on unless `0`).
fn serial() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RESIZE_SERIAL").is_none_or(|v| v != "0"))
}

/// Offset in the main image of the allocator's lock (taken at `+0x4b40`):
/// its first 8 bytes hold the owning thread's id in the high half, `-1`
/// when free.
const ALLOCATOR_LOCK: usize = 0x76b8e70;
/// The longest a resize waits for another of the same owner before it goes
/// on anyway (and says so): a wait that long would be a stall of its own.
const LONGEST_WAIT: Duration = Duration::from_secs(2);

static REAL_RESIZE: AtomicUsize = AtomicUsize::new(0);
static RESIZE_BASE: AtomicUsize = AtomicUsize::new(0);
static RESIZE_WAITS: AtomicU64 = AtomicU64::new(0);
static RESIZE_WAITED_US: AtomicU64 = AtomicU64::new(0);
static RESIZE_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static RESIZE_HELD_LOCK: AtomicU64 = AtomicU64::new(0);

/// Owners some thread is resizing: (which record, the record, the thread).
static OWNERS: Mutex<Vec<(u8, u32, u32)>> = Mutex::new(Vec::new());
static OWNER_LEFT: std::sync::Condvar = std::sync::Condvar::new();

/// What [`one_at_a_time`] took, to give back after the resize.
struct Turn {
    keys: [Option<(u8, u32)>; 2],
    thread: u32,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut owners = OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        for key in self.keys.iter().flatten() {
            if let Some(i) = owners
                .iter()
                .position(|&(k, r, t)| (k, r) == *key && t == self.thread)
            {
                owners.swap_remove(i);
            }
        }
        drop(owners);
        OWNER_LEFT.notify_all();
    }
}

/// Waits while another thread is in the resize for either of `keys`, then
/// marks them as this thread's until the [`Turn`] is dropped. Does not wait
/// when this thread holds the allocator's lock (whoever is inside would need
/// it: a deadlock), nor longer than [`LONGEST_WAIT`].
fn one_at_a_time(
    keys: [Option<(u8, u32)>; 2],
    thread: u32,
    lock_owner: Option<u32>,
) -> Option<Turn> {
    if keys.iter().all(Option::is_none) {
        return None;
    }
    if lock_owner == Some(thread) {
        let seen = RESIZE_HELD_LOCK.fetch_add(1, Ordering::Relaxed) + 1;
        if seen <= 5 || seen.is_power_of_two() {
            tracing::warn!(
                thread,
                seen,
                "resize: called holding the allocator's lock; not waited for others"
            );
        }
        return None;
    }
    let busy = |owners: &Vec<(u8, u32, u32)>| {
        owners
            .iter()
            .any(|&(k, r, t)| t != thread && keys.contains(&Some((k, r))))
    };
    let mut owners = OWNERS.lock().unwrap_or_else(|e| e.into_inner());
    if busy(&owners) {
        let start = Instant::now();
        while busy(&owners) {
            let left = LONGEST_WAIT.saturating_sub(start.elapsed());
            if left.is_zero() {
                let seen = RESIZE_TIMEOUTS.fetch_add(1, Ordering::Relaxed) + 1;
                tracing::warn!(
                    thread,
                    ?keys,
                    seen,
                    "resize: another thread kept the same owner for 2 s; going on without waiting"
                );
                return None;
            }
            owners = OWNER_LEFT
                .wait_timeout(owners, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let waited = start.elapsed();
        let seen = RESIZE_WAITS.fetch_add(1, Ordering::Relaxed) + 1;
        RESIZE_WAITED_US.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
        if seen <= 10 || seen.is_power_of_two() {
            tracing::info!(
                thread,
                ?keys,
                waited_us = waited.as_micros() as u64,
                seen,
                "resize: waited for another thread's resize of the same owner (the #57 race, kept out)"
            );
        }
    }
    owners.extend(keys.iter().flatten().map(|&(k, r)| (k, r, thread)));
    Some(Turn { keys, thread })
}

/// The thread holding the allocator's lock, if any.
fn allocator_lock_owner() -> Option<u32> {
    let base = RESIZE_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    // SAFETY: an aligned qword in the main image's data, which stays mapped;
    // the title reads and writes it with plain and locked 64-bit accesses.
    let word = unsafe { ((base + ALLOCATOR_LOCK) as *const u64).read_volatile() };
    let owner = (word >> 32) as u32;
    (owner != u32::MAX).then_some(owner)
}
static RESIZES: AtomicU64 = AtomicU64::new(0);
static OVERLAPS: AtomicU64 = AtomicU64::new(0);
static NO_SLOT: AtomicU64 = AtomicU64::new(0);
/// Threads inside the resize: `record << 32 | thread`, 0 free.
const SLOTS: usize = 64;
static INSIDE_OBJECT: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static INSIDE_OWNER: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

unsafe extern "system-unwind" fn resize(object: usize, size: usize, owner: usize) -> usize {
    let real: unsafe extern "system-unwind" fn(usize, usize, usize) -> usize =
        // SAFETY: the title's function, stored before the title ran.
        unsafe { std::mem::transmute(REAL_RESIZE.load(Ordering::Relaxed)) };
    RESIZES.fetch_add(1, Ordering::Relaxed);
    let thread = current_thread();
    // SAFETY: the title's object and owner, which the resize reads at these
    // offsets itself (`+0xbc03b5`, `+0xbc0388`).
    let (by_object, by_owner) = unsafe {
        (
            ((object + 0x54) as *const u32).read_volatile(),
            ((owner + 4) as *const u32).read_volatile(),
        )
    };
    let key = |which: u8, record: u32| (record != u32::MAX).then_some((which, record));
    let turn = serial()
        .then(|| {
            one_at_a_time(
                [key(0, by_object), key(1, by_owner)],
                thread,
                allocator_lock_owner(),
            )
        })
        .flatten();
    let call = Call {
        thread,
        object,
        owner,
    };
    let watched = wanted();
    let mine = if watched {
        [
            inside(&INSIDE_OBJECT, by_object, "object+0x54", &call),
            inside(&INSIDE_OWNER, by_owner, "owner+4", &call),
        ]
    } else {
        [None, None]
    };
    // SAFETY: the title's own call, as it made it.
    let out = unsafe { real(object, size, owner) };
    if watched {
        leave(&INSIDE_OBJECT, mine[0], by_object, "object+0x54", &call);
        leave(&INSIDE_OWNER, mine[1], by_owner, "owner+4", &call);
    }
    drop(turn);
    out
}

/// A thread's call of the resize.
struct Call {
    thread: u32,
    object: usize,
    owner: usize,
}

/// Another thread's slot in `slots` holding `record`: its thread.
fn other(slots: &[AtomicU64; SLOTS], record: u32, thread: u32, skip: Option<usize>) -> Option<u32> {
    slots.iter().enumerate().find_map(|(i, s)| {
        let v = s.load(Ordering::Acquire);
        (Some(i) != skip && v != 0 && (v >> 32) as u32 == record && v as u32 != thread)
            .then_some(v as u32)
    })
}

/// Takes a slot of `slots` for `record` on `thread` (told if another thread
/// holds one for it): which, `None` for no record or no free slot.
fn inside(
    slots: &[AtomicU64; SLOTS],
    record: u32,
    which: &'static str,
    call: &Call,
) -> Option<usize> {
    if record == u32::MAX {
        return None;
    }
    if let Some(them) = other(slots, record, call.thread, None) {
        overlap(which, record, them, call, "in");
    }
    let key = u64::from(record) << 32 | u64::from(call.thread);
    let slot = slots.iter().position(|s| {
        s.compare_exchange(0, key, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    });
    if slot.is_none() {
        NO_SLOT.fetch_add(1, Ordering::Relaxed);
    }
    slot
}

/// Gives back `slot` of `slots`, told first if another thread holds one for
/// the same record.
fn leave(
    slots: &[AtomicU64; SLOTS],
    slot: Option<usize>,
    record: u32,
    which: &'static str,
    call: &Call,
) {
    let Some(slot) = slot else {
        return;
    };
    if let Some(them) = other(slots, record, call.thread, Some(slot)) {
        overlap(which, record, them, call, "out");
    }
    slots[slot].store(0, Ordering::Release);
}

#[cold]
fn overlap(which: &'static str, record: u32, them: u32, call: &Call, way: &'static str) {
    let seen = OVERLAPS.fetch_add(1, Ordering::Relaxed) + 1;
    if seen <= 50 || seen.is_power_of_two() {
        let callers = callers();
        tracing::warn!(
            which,
            record,
            thread = call.thread,
            other_thread = them,
            object = format_args!("{:#x}", call.object),
            owner = format_args!("{:#x}", call.owner),
            way,
            callers = %callers,
            seen,
            "list watch: two threads in the allocator's resize for one owner at once"
        );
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
                resizes = RESIZES.load(Ordering::Relaxed),
                resize_overlaps = OVERLAPS.load(Ordering::Relaxed),
                resize_no_slot = NO_SLOT.load(Ordering::Relaxed),
                resize_waits = RESIZE_WAITS.load(Ordering::Relaxed),
                resize_waited_ms = RESIZE_WAITED_US.load(Ordering::Relaxed) / 1000,
                resize_timeouts = RESIZE_TIMEOUTS.load(Ordering::Relaxed),
                resize_held_lock = RESIZE_HELD_LOCK.load(Ordering::Relaxed),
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
    fn a_second_thread_in_the_resize_for_one_owner_is_told() {
        let slots: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
        let on = |thread| Call {
            thread,
            object: 0,
            owner: 0,
        };
        let before = OVERLAPS.load(Ordering::Relaxed);
        // One thread in and out, then in again for itself: nothing told.
        let a = inside(&slots, 7, "t", &on(100));
        assert!(a.is_some());
        let again = inside(&slots, 7, "t", &on(100));
        leave(&slots, again, 7, "t", &on(100));
        // Another owner on another thread: nothing told.
        let b = inside(&slots, 8, "t", &on(200));
        assert_eq!(OVERLAPS.load(Ordering::Relaxed), before);
        // The same owner on another thread: told going in, and the first
        // thread tells it going out.
        let c = inside(&slots, 7, "t", &on(300));
        assert_eq!(OVERLAPS.load(Ordering::Relaxed), before + 1);
        leave(&slots, a, 7, "t", &on(100));
        assert_eq!(OVERLAPS.load(Ordering::Relaxed), before + 2);
        leave(&slots, c, 7, "t", &on(300));
        leave(&slots, b, 8, "t", &on(200));
        assert!(slots.iter().all(|s| s.load(Ordering::Relaxed) == 0));
        // No record: no slot.
        assert_eq!(inside(&slots, u32::MAX, "t", &on(100)), None);
    }

    #[test]
    fn a_resize_waits_for_another_of_the_same_owner_only() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        // Records far from anything another test could use.
        let a = [Some((0, 900_001)), Some((1, 900_002))];
        let b = [Some((0, 900_003)), None];
        let first = one_at_a_time(a, 1, None).expect("a turn");
        // Another owner on another thread: no wait.
        let other = one_at_a_time(b, 2, None).expect("a turn");
        drop(other);
        // The same owner (by either record) on another thread waits until the
        // first is done.
        let done = Arc::new(AtomicBool::new(false));
        let seen_done = done.clone();
        let waiter = std::thread::spawn(move || {
            let turn = one_at_a_time([None, Some((1, 900_002))], 3, None).expect("a turn");
            let after = seen_done.load(Ordering::SeqCst);
            drop(turn);
            after
        });
        std::thread::sleep(Duration::from_millis(100));
        done.store(true, Ordering::SeqCst);
        drop(first);
        assert!(
            waiter.join().unwrap(),
            "the second went in before the first left"
        );
        // Holding the allocator's lock: no wait, no turn.
        let held = one_at_a_time(a, 4, None).expect("a turn");
        assert!(one_at_a_time(a, 5, Some(5)).is_none());
        drop(held);
        // No record at all: nothing to do.
        assert!(one_at_a_time([None, None], 6, None).is_none());
        assert!(OWNERS.lock().unwrap().iter().all(|o| o.1 < 900_000));
    }

    #[test]
    fn the_walk_bytes_are_the_ones_dumped() {
        assert_eq!(WALK[..4], [0x66, 0x41, 0x39, 0xc8]);
        assert_eq!(WALK[WALK.len() - 2..], [0xeb, 0xea]);
    }
}
