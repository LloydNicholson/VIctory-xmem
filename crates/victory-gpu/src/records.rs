use std::collections::HashMap;
use std::sync::atomic::{
    AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::descriptor::host::HostHeap;
use crate::descriptor::{Heap, VIEW_TAG, View};

pub(crate) const SLOTS: u32 = 1 << 20;
pub(crate) const RESERVED: u32 = 2 * victory_shader::emit::RECORDS_CHUNKS + 2;
pub(crate) const BUFFER: u32 = 1 << 31;
pub(crate) const UNCOVERED: u32 = 1 << 30;
pub(crate) const SLOT: u32 = victory_shader::emit::RECORD_SLOTS;
const ROW: usize = 16;
const ROWS: usize =
    (victory_shader::emit::RECORDS_ENTRIES + victory_shader::emit::RECORDS_SHAPES) as usize;
const SHARDS: usize = 64;
const AUDIT: u32 = 8192;
const LONG: u32 = 64;
const BUSY: u32 = 1 << 30;
const SIDE: usize = 64 << 20;
const PLACES: usize = victory_shader::emit::RECORD_PLACES as usize;
const PLACE: usize = 16;
const KICKS: usize = 64;
const MOST: u64 = 64 << 10;

type Shard = Mutex<HashMap<u64, u32, std::hash::BuildHasherDefault<crate::host::AddressHash>>>;

pub(crate) struct Canon {
    heap: &'static Heap,
    pub(crate) host: &'static HostHeap,
    start: u64,
    keys: Box<[AtomicU64]>,
    refs: Box<[AtomicU32]>,
    named: Box<[AtomicU32]>,
    shards: Box<[Shard]>,
    free: Mutex<Vec<u32>>,
    next: AtomicU32,
    cursor: AtomicU32,
}

unsafe impl Send for Canon {}
unsafe impl Sync for Canon {}

static STATS: [AtomicU64; 34] = [const { AtomicU64::new(0) }; 34];
static STEP: AtomicU32 = AtomicU32::new(1);
static REST: AtomicU32 = AtomicU32::new(u32::MAX);

fn step() -> u32 {
    STEP.load(Relaxed)
}
const MADE: usize = 0;
const FREED: usize = 1;
const TOLD: usize = 2;
const MOVED: usize = 3;
const STALE: usize = 4;
const RESTED: usize = 16;
pub(crate) const SCANNED: usize = 5;
pub(crate) const SLOW: usize = 6;
const COPIED: usize = 7;
const COPIED_BYTES: usize = 8;
const LEFT: usize = 9;
const STOOD: usize = 10;
const FULL: usize = 11;
pub(crate) const FRESH: usize = 12;
pub(crate) const WRITTEN: usize = 13;
pub(crate) const AGAIN: usize = 14;
pub(crate) const FIRST: usize = 15;
pub(crate) const UNPLANNED: usize = 17;
pub(crate) const APART: usize = 20;
const UNMADE: usize = 21;
const UNPLACED: usize = 22;
const TOLD_MADE: usize = 23;
const CREATED_STOOD: usize = 24;
const CREATED_MADE: usize = 25;
/// Whole view records the title copied whose slot was not ready: told at once.
const AT_COPY: usize = 26;
/// Of them, textures given their host copy there.
const AT_COPY_MADE: usize = 27;
/// Records our own calls wrote whose slot was not ready: told at once.
const AT_CALL: usize = 28;
/// Of those not ready, left to the next round: over the frame's budget, or
/// the card short of room.
const AT_LEFT: usize = 29;
/// Records our calls wrote over a view, whose new slot the old view stood
/// in for at once; and those it could not ([`stood_at_call`]).
const CALL_STOOD: usize = 30;
const CALL_NOT_STOOD: usize = 31;
/// [`stand_at_call`]: records looked at, and nanoseconds spent on those
/// whose slot was not ready (the rest cost three loads each).
const CALL_LOOKED: usize = 32;
const CALL_NS: usize = 33;

pub(crate) fn count(what: usize, n: u64) {
    STATS[what].fetch_add(n, Relaxed);
}

pub(crate) fn apart(address: u64, len: u64, format: u32, unordered: bool) {
    if STATS[APART].fetch_add(1, Relaxed) < 24 {
        tracing::warn!(
            address = format_args!("{address:#x}"),
            len,
            format,
            unordered,
            covered = covered(address, len),
            "records: a buffer view read by number is made on a copy apart from title memory"
        );
    }
}

pub(crate) fn unmade(view: &View) -> bool {
    let Some((start, len)) = range(view).filter(|&(start, len)| start != 0 && len != 0) else {
        return false;
    };
    static SAID: AtomicU32 = AtomicU32::new(0);
    STATS[UNMADE].fetch_add(1, Relaxed);
    if SAID.fetch_add(1, Relaxed) < 16 {
        tracing::warn!(
            start = format_args!("{start:#x}"),
            len,
            covered = covered(start, len),
            word = format_args!("{:#x}", crate::descriptor::host::slot_word(view)),
            "records: a buffer view read by number could not be made yet; it is tried again when it is next named"
        );
    }
    true
}

pub(crate) fn canon() -> &'static Canon {
    static CANON: OnceLock<Canon> = OnceLock::new();
    let mut fresh = false;
    let c = CANON.get_or_init(|| {
        fresh = true;
        Canon::new()
    });
    if fresh {
        READY.store(std::ptr::from_ref(c) as usize, Release);
        for (chunk, buffer, bytes) in crate::um::mirrors() {
            c.show(chunk, &buffer, bytes);
        }
        match table() {
            Some(t) => c.host.raw_at(
                victory_shader::emit::records() + 2 * victory_shader::emit::RECORDS_CHUNKS,
                &t.buffer,
                t.offset,
                (ROWS * ROW) as u64,
            ),
            None => tracing::error!(
                "records: no table of the views' places; buffers read by their records read nothing"
            ),
        }
        match places() {
            Some(p) => c.host.raw_at(
                victory_shader::emit::records() + 2 * victory_shader::emit::RECORDS_CHUNKS + 1,
                &p.card.buffer,
                p.card.offset,
                (PLACES * PLACE) as u64,
            ),
            None => tracing::error!(
                "records: no table of the views' slots; textures read by their records read nothing"
            ),
        }
        tracing::info!(
            slots = SLOTS,
            first = victory_shader::emit::records(),
            "records: the card reads the title's view records and its memory by address"
        );
    }
    c
}

static READY: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn mirrored(chunk: usize, buffer: &ID3D12Resource, bytes: u64) {
    let at = READY.load(Acquire);
    if at != 0 {
        unsafe { &*(at as *const Canon) }.show(chunk, buffer, bytes);
    }
}

pub(crate) fn before_send() {
    crate::um::mirror_wanted();
}

fn shard_of(key: u64) -> usize {
    (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize % SHARDS
}

fn key_of(i: u32, generation: u32) -> u64 {
    u64::from(generation) << 32 | u64::from(i)
}

fn read(handle: u64) -> [u32; 4] {
    unsafe { (handle as *const [u32; 4]).read_volatile() }
}

struct Table {
    buffer: ID3D12Resource,
    offset: u64,
    data: usize,
}

unsafe impl Send for Table {}
unsafe impl Sync for Table {}

impl Table {
    fn new(bytes: usize, name: &'static str, said: &'static str) -> Option<Table> {
        let card = Some(crate::um::own(bytes, true)).flatten().and_then(|at| {
            let (buffer, offset) = crate::um::mirror_at(at as u64, bytes as u64)?;
            Some(Table {
                buffer,
                offset,
                data: at,
            })
        });
        let table = match card {
            Some(table) => table,
            None => {
                let (buffer, data) = crate::host::host()?.upload_buffer(bytes as u64)?;
                crate::host::name(&buffer, || name.to_owned());
                Table {
                    buffer,
                    offset: 0,
                    data: data as usize,
                }
            }
        };
        unsafe { std::ptr::write_bytes(table.data as *mut u8, 0, bytes) };
        tracing::info!(
            at = format_args!("{:#x}", table.data),
            mb = bytes >> 20,
            card = crate::um::dedicated_vram(table.data, bytes),
            "records: {said}"
        );
        Some(table)
    }
}

fn table() -> Option<&'static Table> {
    static TABLE: OnceLock<Option<Table>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            Table::new(
                ROWS * ROW,
                "where the views of title memory lie, by record",
                "the table of the views' places",
            )
        })
        .as_ref()
}

struct Places {
    card: Table,
    held: Box<[AtomicU32]>,
    moving: Mutex<()>,
}

fn places() -> Option<&'static Places> {
    static PLACES_TABLE: OnceLock<Option<Places>> = OnceLock::new();
    PLACES_TABLE
        .get_or_init(|| {
            Some(Places {
                card: Table::new(
                    PLACES * PLACE,
                    "the views' slots, by record",
                    "the table of the views' slots",
                )?,
                held: (0..PLACES).map(|_| AtomicU32::new(0)).collect(),
                moving: Mutex::new(()),
            })
        })
        .as_ref()
}

fn places_of(key: u64) -> [usize; 2] {
    victory_shader::emit::record_places(key as u32, (key >> 32) as u32)
        .map(|place| place as usize % PLACES)
}

impl Places {
    fn put(&self, at: usize, key: u64, slot: u32) {
        let to = (self.card.data + at * PLACE) as *mut u32;
        unsafe {
            to.add(2).write_volatile(0);
            to.write_volatile(key as u32);
            to.add(1).write_volatile((key >> 32) as u32);
            to.add(2).write_volatile(slot);
        }
        self.held[at].store(slot, Release);
    }

    fn find(&self, keys: &[AtomicU64], key: u64) -> u32 {
        for at in places_of(key) {
            let slot = self.held[at].load(Acquire);
            if slot != 0
                && keys
                    .get(slot as usize)
                    .is_some_and(|k| k.load(Acquire) == key)
            {
                return slot;
            }
        }
        0
    }

    fn way(&self, keys: &[AtomicU64], first: usize) -> Option<Vec<usize>> {
        let mut way = vec![first];
        while let Some(&at) = way.last() {
            let slot = self.held[at].load(Acquire);
            if slot == 0 {
                return Some(way);
            }
            if way.len() > KICKS {
                return None;
            }
            let [a, b] = places_of(keys.get(slot as usize)?.load(Acquire));
            let next = if a == at { b } else { a };
            if way.contains(&next) {
                return None;
            }
            way.push(next);
        }
        None
    }

    fn insert(&self, keys: &[AtomicU64], key: u64, slot: u32) -> bool {
        let _moving = self.moving.lock().unwrap_or_else(|e| e.into_inner());
        let [a, b] = places_of(key);
        let Some(way) = self.way(keys, a).or_else(|| self.way(keys, b)) else {
            return false;
        };
        for pair in way.windows(2).rev() {
            let moved = self.held[pair[0]].load(Acquire);
            let Some(moved_key) = keys.get(moved as usize).map(|k| k.load(Acquire)) else {
                return false;
            };
            self.put(pair[1], moved_key, moved);
        }
        self.put(way[0], key, slot);
        true
    }

    fn remove(&self, key: u64, slot: u32) {
        let _moving = self.moving.lock().unwrap_or_else(|e| e.into_inner());
        for at in places_of(key) {
            if self.held[at].load(Acquire) == slot {
                self.put(at, 0, 0);
            }
        }
    }
}

fn row(at: usize, view: Option<&View>) {
    let Some(t) = table() else {
        return;
    };
    if at >= ROWS {
        return;
    }
    let words = match view.map(|view| (kind(view), view)) {
        Some((Kind::Buffer, view)) => match range(view) {
            Some((start, len)) => {
                crate::um::lazy::want(start as usize, len as usize);
                crate::um::cpu_pointer(start, len, "raw address in record");
                [
                    start as u32,
                    (start >> 32) as u32,
                    len.min(u64::from(u32::MAX)) as u32,
                    crate::descriptor::host::slot_word(view),
                ]
            }
            None => [0; 4],
        },
        Some((Kind::Structure, view)) => {
            let at = crate::descriptor::host::view_address(view).unwrap_or(0);
            crate::um::cpu_pointer(at, 1, "acceleration structure");
            [at as u32, (at >> 32) as u32, u32::MAX, 0]
        }
        _ => [0; 4],
    };
    let to = (t.data + at * ROW) as *mut u32;
    for (n, word) in words.into_iter().enumerate() {
        unsafe { to.add(n).write_volatile(word) };
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn seen(words: &[u32; 4]) -> Option<(u64, u32, u32)> {
    use victory_shader::emit::{RECORD_TAG, RECORDS_ENTRIES};
    let t = table()?;
    let [tag, first, second, _] = *words;
    let kind = second >> 30;
    let row = match kind {
        0 => first.min(RECORDS_ENTRIES - 2),
        2 => RECORDS_ENTRIES + (second >> 8 & 0x3F_FFFF),
        _ => RECORDS_ENTRIES - 1,
    };
    let at = (t.data + row as usize * ROW) as *const [u32; 4];
    let [off_lo, off_hi, table_len, word] = unsafe { at.read_volatile() };
    let at_lo = if kind == 0 { 0 } else { first };
    let at_hi = match kind {
        2 => second & 0xFF,
        1 => second & 0x7FFF,
        _ => 0,
    };
    let (lo, carry) = at_lo.overflowing_add(off_lo);
    let hi = at_hi.wrapping_add(off_hi).wrapping_add(u32::from(carry));
    let code = second >> 15 & 0x7FFF;
    let constant_len = if code < 0x4000 {
        code
    } else {
        (code & 0x3FFF) << 8
    };
    let len = if kind == 1 { constant_len } else { table_len };
    let len = if tag == RECORD_TAG { len } else { 0 };
    Some((u64::from(hi) << 32 | u64::from(lo), len, word))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn expected(view: &View) -> Option<(u64, u64, u32, bool, bool)> {
    let (start, len) = range(view)?;
    Some((
        start,
        len,
        crate::descriptor::host::slot_word(view),
        typed(view),
        start == 0 || len == 0 || covered(start, len),
    ))
}

/// The range a program reading `view` as raw bytes finds for its record in
/// the table ([`row`]: the first byte's title address and the length), for
/// the record to carry it (`victory_shader::emit::records_carry_ranges`).
/// None for a constant buffer view, whose record names it whole, and for a
/// view of no buffer (no bytes there either).
pub(crate) fn carried_range(view: &View) -> Option<(u64, u32)> {
    match kind(view) {
        _ if matches!(view, View::Constant(..)) => None,
        Kind::Buffer => {
            range(view).map(|(start, len)| (start, len.min(u64::from(u32::MAX)) as u32))
        }
        Kind::Structure => Some((
            crate::descriptor::host::view_address(view).unwrap_or(0),
            u32::MAX,
        )),
        Kind::Texture | Kind::Other => None,
    }
}

pub(crate) fn entry_made(i: u32, view: Option<&View>) {
    if i < victory_shader::emit::RECORDS_ENTRIES - 1 {
        row(i as usize, view);
    }
}

pub(crate) fn shape_made(n: u32, view: &View) {
    row(
        victory_shader::emit::RECORDS_ENTRIES as usize + n as usize,
        Some(view),
    );
}

impl Canon {
    fn new() -> Canon {
        crate::descriptor::host::probe_view_limit();
        let made = (victory_shader::emit::records() != 0)
            .then(|| crate::descriptor::canon_heap(SLOTS))
            .flatten()
            .and_then(|heap| heap.host().map(|host| (heap, host)));
        let Some((heap, host)) = made else {
            crate::host::fail(format_args!(
                "records: the heap of views by record could not be made, and shaders read their views through it"
            ));
        };
        let host: &'static HostHeap = unsafe { &*std::ptr::from_ref(host) };
        let cells = |n: u32| (0..n).map(|_| AtomicU32::new(0)).collect::<Box<[_]>>();
        Canon {
            heap,
            host,
            start: heap.start,
            keys: (0..SLOTS).map(|_| AtomicU64::new(0)).collect(),
            refs: cells(SLOTS),
            named: cells(SLOTS),
            shards: (0..SHARDS).map(|_| Shard::default()).collect(),
            free: Mutex::new(Vec::new()),
            next: AtomicU32::new(1),
            cursor: AtomicU32::new(1),
        }
    }

    fn show(&self, chunk: usize, buffer: &ID3D12Resource, bytes: u64) {
        let first = victory_shader::emit::records();
        let chunk = chunk as u32;
        if first == 0 || chunk >= victory_shader::emit::RECORDS_CHUNKS {
            return;
        }
        self.host.raw_at(first + chunk, buffer, 0, bytes);
        self.host.raw_uav_at(
            first + victory_shader::emit::RECORDS_CHUNKS + chunk,
            buffer,
            0,
            bytes,
        );
    }

    pub(crate) fn heap(&self) -> &'static Heap {
        self.heap
    }

    pub(crate) fn handle(&self, slot: u32) -> u64 {
        self.start + u64::from(slot) * 32
    }

    pub(crate) fn holds(&self, slot: u32, key: u64) -> bool {
        slot != 0
            && self
                .keys
                .get(slot as usize)
                .is_some_and(|k| k.load(Acquire) == key)
    }

    pub(crate) fn touch(&self, slot: u32) {
        let now = step();
        if let Some(named) = self.named.get(slot as usize)
            && named.load(Relaxed) != now
        {
            named.store(now, Relaxed);
        }
    }

    fn take(&self) -> u32 {
        if let Some(slot) = self.free.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return slot;
        }
        let slot = self.next.fetch_add(1, AcqRel);
        if slot < SLOTS {
            return slot;
        }
        self.next.store(SLOTS, Release);
        0
    }

    pub(crate) fn slot(&self, key: u64, view: &View, now: bool) -> u32 {
        let frame = step();
        let shard = &self.shards[shard_of(key)];
        let slot = {
            let mut map = shard.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&slot) = map.get(&key) {
                self.named[slot as usize].store(frame, Relaxed);
                return slot;
            }
            let mut slot = self.take();
            if slot == 0 {
                drop(map);
                let rest = REST.load(Relaxed);
                self.reclaim(SLOTS, rest, rest);
                map = shard.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(&slot) = map.get(&key) {
                    return slot;
                }
                slot = self.take();
                if slot == 0 {
                    if STATS[FULL].fetch_add(1, Relaxed) == 0 {
                        tracing::error!("records: every view slot is held; new views read nothing");
                    }
                    return 0;
                }
            }
            self.named[slot as usize].store(frame, Relaxed);
            self.keys[slot as usize].store(key, Release);
            let words = [VIEW_TAG, key as u32, (key >> 32) as u32, slot];
            unsafe { (self.handle(slot) as *mut [u32; 4]).write_volatile(words) };
            if !places().is_some_and(|p| p.insert(&self.keys, key, slot))
                && STATS[UNPLACED].fetch_add(1, Relaxed) == 0
            {
                tracing::error!(
                    key = format_args!("{key:#x}"),
                    slot,
                    "records: no place in the table of the views' slots; the view reads nothing"
                );
            }
            map.insert(key, slot);
            slot
        };
        STATS[MADE].fetch_add(1, Relaxed);
        if now {
            self.host.mirror(slot, self.handle(slot), true);
        } else {
            self.ready_at_creation(slot, view);
        }
        slot
    }

    /// A texture view's new slot, made ready as the view is created: the
    /// title may copy its record into a heap that work already sent reads
    /// (as the console allows: a record there is whole once written), and
    /// that work read the slot as zeros until a round told it (census u4 to
    /// u7: black for a frame, told a frame late). A slot that showed an
    /// earlier view of the same placed texture stands in for it; a view of a
    /// texture object with a host copy is made at once. Nothing gets a host
    /// copy here. Off with `VICTORY_READY_AT_CREATION=0`.
    fn ready_at_creation(&self, slot: u32, view: &View) {
        static ON: OnceLock<bool> = OnceLock::new();
        let on = *ON.get_or_init(|| {
            let on = std::env::var("VICTORY_READY_AT_CREATION").map_or(true, |v| v.trim() != "0");
            tracing::info!(
                on,
                "records: texture view slots made ready at the view's creation (VICTORY_READY_AT_CREATION)"
            );
            on
        });
        if !on {
            return;
        }
        match view {
            View::Placed(false, resource, desc) if resource[0] != 1 => {
                let id = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    (resource[0], &resource[2..13], &desc[10..12]).hash(&mut h);
                    h.finish()
                };
                static LAST: OnceLock<Mutex<HashMap<u64, u32>>> = OnceLock::new();
                let before = LAST
                    .get_or_init(Default::default)
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, slot);
                if let Some(before) = before
                    && before != slot
                    && self.host.stand_in(slot, before)
                {
                    STATS[CREATED_STOOD].fetch_add(1, Relaxed);
                    crate::descriptor::host::note_slot(slot, 36);
                }
            }
            View::Shader(r, _) if !crate::resource::host_waits(*r as crate::object::This) => {
                self.host.mirror(slot, self.handle(slot), false);
                STATS[CREATED_MADE].fetch_add(1, Relaxed);
                crate::descriptor::host::note_slot(slot, 35);
            }
            _ => {}
        }
    }

    fn hold(&self, slot: u32, key: u64) -> bool {
        let Some(refs) = self.refs.get(slot as usize) else {
            return false;
        };
        if refs.fetch_add(1, AcqRel) < BUSY && self.keys[slot as usize].load(Acquire) == key {
            return true;
        }
        refs.fetch_sub(1, AcqRel);
        false
    }

    fn release(&self, slot: u32) {
        if let Some(refs) = self.refs.get(slot as usize) {
            self.named[slot as usize].store(step(), Relaxed);
            refs.fetch_sub(1, AcqRel);
        }
    }

    fn reclaim(&self, most: u32, rest: u32, long: u32) {
        let end = self.next.load(Acquire).min(SLOTS);
        if end <= 1 || rest == u32::MAX {
            return;
        }
        let aged = |slot: u32| step().saturating_sub(self.named[slot as usize].load(Relaxed));
        for _ in 0..most.min(end - 1) {
            let mut slot = self.cursor.fetch_add(1, Relaxed);
            if slot >= end {
                self.cursor.store(2, Relaxed);
                slot = 1;
            }
            let key = self.keys[slot as usize].load(Acquire);
            if key == 0 || self.refs[slot as usize].load(Acquire) != 0 || aged(slot) < rest {
                continue;
            }
            if aged(slot) < long {
                // Diagnostics (census, black slots read before the round
                // that tells them): `VICTORY_NO_REST=1` puts no slot to
                // rest, so one a record names again still shows its view.
                static NO_REST: OnceLock<bool> = OnceLock::new();
                if *NO_REST.get_or_init(|| {
                    let on = crate::switch::on("VICTORY_NO_REST");
                    tracing::info!(on, "records: no view slot put to rest (VICTORY_NO_REST)");
                    on
                }) {
                    continue;
                }
                if self.host.rests(slot) {
                    continue;
                }
                if let Some(view) = crate::descriptor::view_of(key as u32, (key >> 32) as u32) {
                    self.host.rest(slot);
                    STATS[RESTED].fetch_add(1, Relaxed);
                    if self.refs[slot as usize].load(Acquire) != 0 || aged(slot) < rest {
                        self.host.mirror(
                            slot,
                            self.handle(slot),
                            matches!(kind(&view), Kind::Buffer),
                        );
                    }
                    continue;
                }
            }
            {
                let mut map = self.shards[shard_of(key)]
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if aged(slot) < rest
                    || self.refs[slot as usize]
                        .compare_exchange(0, BUSY, AcqRel, Acquire)
                        .is_err()
                {
                    continue;
                }
                map.remove(&key);
                if let Some(p) = places() {
                    p.remove(key, slot);
                }
                self.keys[slot as usize].store(0, Release);
                unsafe { (self.handle(slot) as *mut [u32; 4]).write_volatile([0; 4]) };
            }
            self.host.mirror(slot, self.handle(slot), false);
            self.refs[slot as usize].store(0, Release);
            self.free
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(slot);
            STATS[FREED].fetch_add(1, Relaxed);
        }
    }

    fn long(&self, rest: u32) -> u32 {
        let crowded = self.next.load(Relaxed) > SLOTS / 2
            && self.free.lock().unwrap_or_else(|e| e.into_inner()).len() < (SLOTS / 16) as usize;
        if crowded {
            rest.saturating_mul(LONG)
        } else {
            u32::MAX
        }
    }
}

fn typed(view: &View) -> bool {
    matches!(
        crate::descriptor::host::view_elements(view),
        Some((0, false, _))
    )
}

fn range(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Constant(address, size) => Some((*address, u64::from(*size))),
        View::Shader(r, None) | View::Unordered(r, _, None) => {
            let (data, len) = crate::resource::buffer_bytes(*r as crate::object::This)?;
            Some((data as u64, len))
        }
        _ => crate::descriptor::host::buffer_range(view),
    }
}

fn covered(start: u64, len: u64) -> bool {
    const PAGE: u64 = 1 << 16;
    let len = len.max(1);
    if len <= 64 * PAGE {
        return crate::um::covers(start, len);
    }
    let last = start + len - 1;
    (0..=(last - start) / (16 * PAGE)).all(|step| crate::um::covers(start + step * 16 * PAGE, 1))
        && crate::um::covers(last, 1)
}

enum Kind {
    Buffer,
    Structure,
    Texture,
    Other,
}

fn kind(view: &View) -> Kind {
    const STRUCTURE: u32 =
        windows::Win32::Graphics::Direct3D12::D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE
            .0 as u32;
    let object = |r: &usize| crate::resource::buffer_bytes(*r as crate::object::This).is_some();
    match view {
        View::Constant(..) => Kind::Buffer,
        View::Placed(_, resource, _) if resource[0] == 1 => Kind::Buffer,
        View::Placed(..) => Kind::Texture,
        View::Shader(_, Some(desc)) if desc[1] == STRUCTURE => Kind::Structure,
        View::Shader(r, _) | View::Unordered(r, _, _) if object(r) => Kind::Buffer,
        View::Shader(..) | View::Unordered(..) => Kind::Texture,
        View::Sampler(_) | View::ConsoleSampler(_) => Kind::Other,
    }
}

pub(crate) fn describe(view: &View, i: u32, generation: u32) -> u32 {
    match kind(view) {
        Kind::Buffer => {
            let mut word = BUFFER;
            if let Some((start, bytes)) = range(view)
                && start != 0
                && bytes != 0
            {
                crate::um::lazy::want(start as usize, bytes as usize);
                if !covered(start, bytes) {
                    word |= UNCOVERED;
                }
            }
            if typed(view) {
                word |= canon().slot(key_of(i, generation), view, true);
            }
            word
        }
        Kind::Structure => BUFFER,
        Kind::Texture => canon().slot(key_of(i, generation), view, false),
        Kind::Other => 0,
    }
}

pub(crate) fn viewed(words: &[u32; 4]) -> bool {
    words[0] == VIEW_TAG && (words[3] & BUFFER == 0 || words[3] & SLOT != 0)
}

fn made(c: &Canon, key: u64, words: &[u32; 4]) -> u32 {
    let buffer = words[3] & BUFFER != 0;
    match crate::descriptor::view_of(words[1], words[2]) {
        Some(view)
            if match kind(&view) {
                Kind::Texture => !buffer,
                Kind::Buffer => buffer && typed(&view),
                Kind::Structure | Kind::Other => false,
            } =>
        {
            c.slot(key, &view, buffer)
        }
        _ => 0,
    }
}

pub(crate) fn resolve(c: &Canon, words: &[u32; 4]) -> u32 {
    let key = key_of(words[1], words[2]);
    let named = words[3] & SLOT;
    if c.holds(named, key) {
        return named;
    }
    let found = places().map_or(0, |p| p.find(&c.keys, key));
    if found != 0 {
        return found;
    }
    STATS[STALE].fetch_add(1, Relaxed);
    made(c, key, words)
}

/// Census: the title texture view slot `slot` is the slot of, if any (for a
/// placed view, the resource made for its placement, never made here).
pub(crate) fn texture_of_slot(slot: u32) -> Option<usize> {
    let key = canon().keys.get(slot as usize)?.load(Acquire);
    if key == 0 {
        return None;
    }
    match crate::descriptor::view_of(key as u32, (key >> 32) as u32)? {
        View::Shader(r, _) | View::Unordered(r, _, _) => Some(r),
        View::Placed(false, resource, desc) if resource[0] != 1 => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            crate::resource::texture_at_made(address, &resource).map(|p| p.this() as usize)
        }
        _ => None,
    }
}

pub(crate) fn slot_at(handle: u64) -> Option<u32> {
    let c = canon();
    let words = read(handle);
    if !viewed(&words) {
        return None;
    }
    Some(resolve(c, &words)).filter(|&slot| slot != 0)
}

pub(crate) fn place(handle: u64) -> Option<(u64, u64)> {
    range(&crate::descriptor::view(handle)?)
}

pub(crate) fn reached(handle: u64) -> bool {
    place(handle).is_none_or(|(start, len)| start == 0 || len == 0 || covered(start, len))
}

pub(crate) fn told(heap: &Heap, index: u32, handle: u64) {
    if let Some(cell) = heap.named.get(index as usize) {
        told_at(canon(), cell, handle, 34);
    }
}

/// `how`: the slot event noted ([`crate::descriptor::host::note_slot`]):
/// 30 found among the pages written, 33 by the audit, 34 by a call.
fn told_at(c: &Canon, cell: &AtomicU32, handle: u64, how: u8) {
    let words = read(handle);
    let viewed = viewed(&words);
    if !viewed && cell.load(Relaxed) == 0 {
        return;
    }
    let mut slot = 0;
    if viewed {
        let key = key_of(words[1], words[2]);
        slot = resolve(c, &words);
        if slot == cell.load(Relaxed) {
            c.touch(slot);
            return;
        }
        let mut tries = 0;
        while slot != 0 && !c.hold(slot, key) {
            tries += 1;
            slot = if tries < 4 { made(c, key, &words) } else { 0 };
        }
    }
    let old = cell.swap(slot, AcqRel);
    STATS[MOVED].fetch_add(1, Relaxed);
    if slot != 0 {
        crate::descriptor::host::note_slot(slot, how);
        // Census: the title slot named another view before (41) or nothing (42).
        if old != slot {
            crate::descriptor::host::note_slot(slot, if old != 0 { 41 } else { 42 });
        }
    }
    if old != 0 && old != slot {
        crate::descriptor::host::note_slot(old, 32);
    }
    let texture = words[3] & BUFFER == 0;
    let replaces = slot != 0 && old != 0 && slot != old && texture;
    // A view that replaces one this title slot showed (a title streaming a
    // texture in writes its view anew with more mips): shaders read the new
    // slot from the title's record as soon as the title wrote it, so it must
    // not be null meanwhile. Its texture gets its host copy now rather than
    // at a first use heap-indexing shaders never show (made null, the slot
    // read black for a frame, then grey, then the texture: census run u4),
    // the old view stands in first, and the new one is shown after its
    // upload ([`crate::descriptor::host::HostHeap::texture_slots_flip`]).
    let ready = replaces && told_ready();
    // Census u9: with no slot put to rest, the black slots were views of
    // textures with no host copy when told, made null. Every such texture
    // gets its host copy when its view is told, not at a first use shaders
    // never show (with a shorter wait for rounds, black slots about half of
    // run u4's: runs u11-u21). Off with `VICTORY_MAKE_AT_TOLD=0`.
    static MAKE_AT_TOLD: OnceLock<bool> = OnceLock::new();
    let make_all = slot != 0
        && texture
        && *MAKE_AT_TOLD.get_or_init(|| {
            let on = std::env::var("VICTORY_MAKE_AT_TOLD").map_or(true, |v| v.trim() != "0");
            tracing::info!(on, "records: textures told get their host copy at once (VICTORY_MAKE_AT_TOLD)");
            on
        });
    if (ready || make_all) && let Some(resource) = waiting_texture(words[1], words[2]) {
        if how == 40 && tell_at_call_on() {
            // Told at our call: the host copy is the next round's to make,
            // if a record still names the view then.
            make_later(resource, slot, key_of(words[1], words[2]));
        } else {
            let _ = crate::resource::host_copy(resource as crate::object::This);
            STATS[TOLD_MADE].fetch_add(1, Relaxed);
        }
    }
    let stood = |c: &Canon| {
        let stood = c.host.stand_in(slot, old);
        if stood {
            STATS[STOOD].fetch_add(1, Relaxed);
            crate::descriptor::host::note_slot(slot, 31);
        }
        stood
    };
    if ready {
        stood(c);
    }
    if slot != 0 && c.host.quick_key(slot) != key_of(words[1], words[2]) {
        c.host.mirror(slot, c.handle(slot), !texture);
    }
    if replaces && !ready {
        stood(c);
    }
    // (Let go of once it stood in: until then nothing may take it.)
    if old != 0 {
        c.release(old);
    }
}

/// Whether the title's copies into its marked heap tell their whole view
/// records at once ([`copied_now`]): on unless `VICTORY_TOLD_AT_COPY=0`.
pub(crate) fn told_at_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        // (Off by default: runs u15-u18 found no fewer black slots.)
        let on = std::env::var("VICTORY_TOLD_AT_COPY").is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "records: view records the title copies are told as it copies them (VICTORY_TOLD_AT_COPY)");
        on
    })
}

/// A whole view record the title has just copied to `handle` in its marked
/// heap, on the title's thread. The title copies its descriptor tables
/// after it sent work that reads them, and the card read them before a
/// round took the marks (census u14: 95 % of black slots were told 10-45 ms
/// after the list that read them was sent). A record whose slot shows it
/// already (nearly all of them) costs three loads; any other is told now.
#[inline]
/// `how`: 37 a copy of the title's, 40 a call of ours.
pub(crate) fn copied_now(handle: u64, how: u8) {
    let words = read(handle);
    if words[0] != VIEW_TAG || words[3] & BUFFER != 0 {
        return;
    }
    let c = canon();
    let key = key_of(words[1], words[2]);
    let named = words[3] & SLOT;
    if c.holds(named, key) && c.host.quick_key(named) == key {
        return;
    }
    if !budget() {
        STATS[AT_LEFT].fetch_add(1, Relaxed);
        return;
    }
    STATS[if how == 40 { AT_CALL } else { AT_COPY }].fetch_add(1, Relaxed);
    crate::descriptor::told_at_copy(handle, how);
}

/// Whether one more record not ready may be told at once this frame: at most
/// `VICTORY_AT_ONCE_CAP` a frame (64), and only while the card has room.
/// Told at once, a texture gets its host copy; while the title loads it
/// writes ~1450 such records a frame, most written again before a round
/// (run u16: 256 host copies a frame, 9.3 GB, the card ran out and the
/// device went). Those left are told by the next round, as before.
fn budget() -> bool {
    static CAP: OnceLock<u64> = OnceLock::new();
    static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
    static USED: AtomicU64 = AtomicU64::new(0);
    let cap = *CAP.get_or_init(|| {
        let cap = std::env::var("VICTORY_AT_ONCE_CAP")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(64);
        tracing::info!(cap, "records: records not ready told at once, at most this many a frame (VICTORY_AT_ONCE_CAP)");
        cap
    });
    let frame = crate::frame::current();
    if FRAME.swap(frame, Relaxed) != frame {
        USED.store(0, Relaxed);
    }
    USED.load(Relaxed) < cap && crate::resource::room_lately() && USED.fetch_add(1, Relaxed) < cap
}

/// Whether a record our call writes into the title's marked heap is told at
/// once, as the round would tell it ([`tell_at_call`]): off unless
/// `VICTORY_TELL_AT_CALL=1`.
pub(crate) fn tell_at_call_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_TELL_AT_CALL").is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "records: records our calls write are told at once, their host copies made by the next round (VICTORY_TELL_AT_CALL)");
        on
    })
}

/// A record our call just wrote at `handle` in the title's marked heap,
/// told now rather than at the next round. Census u24: of 1,175 slots read
/// black because the title wrote their record while a list that reads it was
/// on the card, 706 had been put to rest and 1,157 were stood in for (by the
/// same texture or one like it) at the round, after the card had read them.
/// Told here, the slot shows its own view (a rested slot whose texture still
/// has its host copy) or what the round would have shown, before the card
/// reads it. No host copy is made here (run u16: a host copy for every record
/// written, 9.3 GB, device lost); the next round makes those the records
/// still name ([`make_later`]), as it made them before. A record whose slot
/// shows it already costs three loads.
#[inline]
pub(crate) fn tell_at_call(handle: u64) {
    let words = read(handle);
    if words[0] != VIEW_TAG || words[3] & BUFFER != 0 {
        return;
    }
    let c = canon();
    let key = key_of(words[1], words[2]);
    let named = words[3] & SLOT;
    if c.holds(named, key) && c.host.quick_key(named) == key {
        return;
    }
    // Only a view the slot can show now: no host copy is made or let go at
    // a call (run u25: told at each call while the title loaded, 38,000 host
    // copies were made and the card ran out of memory). Others wait for the
    // round, as before.
    let began = crate::clock::Instant::now();
    let ready = match crate::descriptor::view_of(words[1], words[2]) {
        Some(view @ View::Placed(..)) => {
            crate::descriptor::host::placed_at_once()
                && crate::descriptor::host::placed_ready_vouched(&view)
        }
        Some(View::Shader(r, _) | View::Unordered(r, _, _)) => {
            !crate::resource::host_waits(r as crate::object::This)
                && crate::resource::made_copy(r as crate::object::This).is_some()
        }
        _ => false,
    };
    if !ready {
        STATS[AT_LEFT].fetch_add(1, Relaxed);
        STATS[CALL_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        return;
    }
    STATS[AT_CALL].fetch_add(1, Relaxed);
    crate::descriptor::tell_at_call(handle);
    crate::descriptor::host::unvouch();
    STATS[CALL_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
}

/// [`tell_at_call`]'s record at `index` of `heap`.
#[cold]
pub(crate) fn told_called(heap: &Heap, index: u32, handle: u64) {
    if let Some(cell) = heap.named.get(index as usize) {
        STATS[CALL_LOOKED].fetch_add(1, Relaxed);
        told_at(canon(), cell, handle, 40);
    }
}

/// Textures told at a call that wait for their host copy: (resource, the
/// view's slot, the view's key).
static MAKE_LATER: Mutex<Vec<(usize, u32, u64)>> = Mutex::new(Vec::new());

fn make_later(resource: usize, slot: u32, key: u64) {
    MAKE_LATER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((resource, slot, key));
}

/// The host copies of textures told at a call, made by the round for the
/// views a record still names (the title writes most of them again before a
/// round while it loads: those are not made).
fn make_told_at_call(c: &Canon) {
    let waiting = std::mem::take(&mut *MAKE_LATER.lock().unwrap_or_else(|e| e.into_inner()));
    for (resource, slot, key) in waiting {
        let named = c.holds(slot, key)
            && c.refs.get(slot as usize).is_some_and(|r| r.load(Acquire) != 0);
        if named && crate::resource::host_waits(resource as crate::object::This) {
            let _ = crate::resource::host_copy(resource as crate::object::This);
            STATS[AT_COPY_MADE].fetch_add(1, Relaxed);
        } else if !named {
            STATS[AT_LEFT].fetch_add(1, Relaxed);
        }
    }
}

/// Whether a view our call wrote over another in the title's marked heap has
/// the old view stand in for it at once ([`stand_at_call`]): off unless
/// `VICTORY_STAND_AT_CALL=1`.
pub(crate) fn stand_at_call_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        // Off unless `=1`: runs u21 and u22 showed another texture's pixels
        // on a face and a body for seconds (memory a texture was placed in
        // again, its host copy not yet uploaded anew).
        let on = std::env::var("VICTORY_STAND_AT_CALL").is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "records: a view our call writes over another shows the old one until it is ready (VICTORY_STAND_AT_CALL)");
        on
    })
}

/// A record our call just wrote at `handle` in the title's marked heap. The
/// title writes a view over another while lists that read the entry are
/// still on the card (census u19: 92 % of black slots, written ~13 ms after
/// the list was sent, read before the next round): if the slot the new view
/// names shows nothing yet, the old view is put in it now, a descriptor and
/// no memory, until the round makes the new one. A record whose slot shows
/// it already costs three loads.
#[inline]
pub(crate) fn stand_at_call(handle: u64) {
    let words = read(handle);
    if words[0] != VIEW_TAG || words[3] & BUFFER != 0 {
        return;
    }
    let c = canon();
    STATS[CALL_LOOKED].fetch_add(1, Relaxed);
    let named = words[3] & SLOT;
    if c.holds(named, key_of(words[1], words[2])) && c.host.quick_key(named) == key_of(words[1], words[2]) {
        return;
    }
    let began = crate::clock::Instant::now();
    crate::descriptor::stand_at_call(handle);
    STATS[CALL_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
}

/// [`stand_at_call`]'s record at `index` of `heap`, whose slot was not ready:
/// the view the title slot showed stands in for it, if it can (a view of the
/// same texture, or one kept as like enough). The round tells it as before.
#[cold]
pub(crate) fn stood_at_call(heap: &Heap, index: u32, handle: u64) {
    let Some(cell) = heap.named.get(index as usize) else {
        return;
    };
    let old = cell.load(Acquire);
    if old == 0 {
        return;
    }
    let c = canon();
    let words = read(handle);
    if !viewed(&words) {
        return;
    }
    let slot = resolve(c, &words);
    if slot == 0 || slot == old {
        return;
    }
    if c.host.stand_in_of(slot, old, true) {
        STATS[CALL_STOOD].fetch_add(1, Relaxed);
        crate::descriptor::host::note_slot(slot, 43);
    } else {
        STATS[CALL_NOT_STOOD].fetch_add(1, Relaxed);
    }
}

/// [`copied_now`]'s record at `index` of `heap`, whose slot was not ready:
/// told, and a texture with no host copy yet given it, so that its slot is
/// made (or shows the neutral texture) rather than null.
#[cold]
pub(crate) fn told_copied(heap: &Heap, index: u32, handle: u64, how: u8) {
    let Some(cell) = heap.named.get(index as usize) else {
        return;
    };
    let c = canon();
    told_at(c, cell, handle, how);
    let words = read(handle);
    if !viewed(&words) || words[3] & BUFFER != 0 {
        return;
    }
    let slot = cell.load(Acquire);
    if slot == 0 || c.host.quick_key(slot) == key_of(words[1], words[2]) {
        return;
    }
    if let Some(resource) = waiting_texture(words[1], words[2]) {
        let _ = crate::resource::host_copy(resource as crate::object::This);
        STATS[AT_COPY_MADE].fetch_add(1, Relaxed);
        c.host.mirror(slot, c.handle(slot), false);
    }
}

/// Whether a replacing view is made ready before it is shown ([`told_at`]):
/// on unless `VICTORY_TOLD_READY=0`.
fn told_ready() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_TOLD_READY").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "records: replacing texture views made ready before shown (VICTORY_TOLD_READY)");
        on
    })
}

/// The title texture record `(i, generation)` views, if it has no host copy yet.
fn waiting_texture(i: u32, generation: u32) -> Option<usize> {
    match crate::descriptor::view_of(i, generation)? {
        View::Shader(r, _) | View::Unordered(r, _, _)
            if crate::resource::host_waits(r as crate::object::This) =>
        {
            Some(r)
        }
        _ => None,
    }
}

pub(crate) fn forgotten(i: u32, generation: u32) {
    let c = canon();
    let key = key_of(i, generation);
    let slot = c.shards[shard_of(key)]
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .copied();
    if let Some(slot) = slot {
        c.host.mirror(slot, c.handle(slot), false);
    }
}

pub(crate) fn round(required: bool) {
    let c = canon();
    make_told_at_call(c);
    let mut all = 0u64;
    let mut sweep = 0u32;
    crate::descriptor::title_view_heaps(|heap| {
        let (start, count) = (heap.start, heap.count());
        let mut runs = crate::port_descriptors::take(start).unwrap_or_default();
        let sources = crate::port_descriptors::sources(start).unwrap_or_default();
        let wrote = crate::port_descriptors::written(start).unwrap_or_default();
        let written = runs.len();
        if required && count != 0 {
            let first = heap.audited.load(Relaxed) % count;
            let len = AUDIT.min(count - first);
            heap.audited.store((first + len) % count, Relaxed);
            runs.push((first, len));
            sweep += count.div_ceil(AUDIT) + 1;
        }
        all += runs.iter().map(|&(_, n)| u64::from(n)).sum::<u64>();
        const A_JOB: usize = 64;
        let cells: &[AtomicU32] = &heap.named;
        crate::jobs::each_view(true, runs.len().div_ceil(A_JOB), &|n| {
            for (k, &(first, len)) in runs.iter().enumerate().skip(n * A_JOB).take(A_JOB) {
                for index in first..(first + len).min(count) {
                    // What wrote it: 30 the title's stores, 38 our calls,
                    // 39 the title's copies; 33 the audit.
                    let how = if k >= written {
                        33
                    } else {
                        match sources.get(index as usize).map(|s| s.swap(0, Relaxed)) {
                            Some(crate::port_descriptors::BY_CALL) => 38,
                            Some(crate::port_descriptors::BY_COPY) => 39,
                            _ => 30,
                        }
                    };
                    if let Some(cell) = cells.get(index as usize) {
                        told_at(c, cell, start + u64::from(index) * 32, how);
                        // Census: when the record was written, for the slot it names.
                        if let Some(at) = wrote.get(index as usize).map(|w| w.load(Relaxed))
                            && at != 0
                            && (how == 38 || how == 39)
                        {
                            let slot = cell.load(Relaxed);
                            if slot != 0 {
                                crate::descriptor::host::note_written(slot, at);
                            }
                        }
                    }
                }
            }
        });
    });
    STATS[TOLD].fetch_add(all, Relaxed);
    if required && sweep != 0 {
        let rest = 2 * sweep + 2;
        REST.store(rest, Relaxed);
        STEP.fetch_add(1, Relaxed);
        c.reclaim(AUDIT, rest, c.long(rest));
    }
}

struct Side {
    at: usize,
    next: AtomicUsize,
}

fn side() -> Option<&'static Side> {
    static SIDE_SPACE: OnceLock<Option<Side>> = OnceLock::new();
    SIDE_SPACE
        .get_or_init(|| {
            let at = crate::um::own(SIDE, false);
            match at {
                Some(at) => tracing::info!(at = format_args!("{at:#x}"), mb = SIDE >> 20, "records: memory of ours among the title's, for what it keeps outside the card's reach"),
                None => tracing::warn!("records: no memory of ours among the title's; what it keeps outside the card's reach reads nothing"),
            }
            at.map(|at| Side { at, next: AtomicUsize::new(0) })
        })
        .as_ref()
}

pub(crate) fn aside(bytes: usize) -> Option<usize> {
    let side = side()?;
    let bytes = bytes.next_multiple_of(32);
    if bytes > SIDE / 4 {
        return None;
    }
    loop {
        let at = side.next.load(Relaxed);
        let (from, to) = if at + bytes > SIDE {
            (0, bytes)
        } else {
            (at, at + bytes)
        };
        if side.next.compare_exchange(at, to, AcqRel, Relaxed).is_ok() {
            return Some(side.at + from);
        }
    }
}

pub(crate) fn copy_aside(list: &crate::host::HostList, from: u64, len: u64) -> Option<u64> {
    if len > MOST {
        if STATS[LEFT].fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                from = format_args!("{from:#x}"),
                len,
                "records: title memory outside the card's reach, too long to copy for a draw; it reads nothing"
            );
        }
        return None;
    }
    let len = len.max(4) as usize;
    let to = aside(len)?;
    STATS[COPIED].fetch_add(1, Relaxed);
    STATS[COPIED_BYTES].fetch_add(len as u64, Relaxed);
    list.defer_host(move || {
        let into = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, len) };
        crate::host::read_there(from as *const u8, into);
    });
    Some(to as u64)
}

pub(crate) fn line(frames: f64) {
    crate::descriptor::host::placed_line(frames);
    let s: Vec<f64> = STATS
        .iter()
        .map(|s| s.swap(0, Relaxed) as f64 / frames)
        .collect();
    let c = canon();
    let (held, free) = (
        c.next.load(Relaxed).min(SLOTS),
        c.free.lock().unwrap_or_else(|e| e.into_inner()).len(),
    );
    tracing::info!(
        "records per frame: {:.0} title slots told, {:.0} changed what they name, {:.1} named a view slot given away; {:.1} view slots made, {:.1} put to rest, {:.1} freed ({held} taken so far, {free} free again), {:.1} stood in for by what their slot showed ({:.1} of them given their host copy at once); as views are created {:.1} stood in for, {:.1} made; {:.1} copied by the title and {:.1} written by our calls before their slot was ready, told at once ({:.1} given their host copy, {:.1} left to the round); {:.1} written by our calls over a view stood in for by it at once, {:.1} could not be ({:.0} looked at, {:.3} ms on those not ready); {:.0} tables looked at by draws, {:.0} of their views brought up to date ({:.0} not made yet, {:.0} written by the shader, {:.0} after the list changed, {:.0} first in the list); outside the card's reach: {:.0} copied for a draw ({:.1} KB), {:.0} left; {:.2} buffer views by number made on a copy apart from title memory; {:.0} tables' bases given outside the tables looked at; {:.1} views by number not made for want of their memory",
        s[TOLD],
        s[MOVED],
        s[STALE],
        s[MADE],
        s[RESTED],
        s[FREED],
        s[STOOD],
        s[TOLD_MADE],
        s[CREATED_STOOD],
        s[CREATED_MADE],
        s[AT_COPY],
        s[AT_CALL],
        s[AT_COPY_MADE],
        s[AT_LEFT],
        s[CALL_STOOD],
        s[CALL_NOT_STOOD],
        s[CALL_LOOKED],
        s[CALL_NS] / 1e6,
        s[SCANNED],
        s[SLOW],
        s[FRESH],
        s[WRITTEN],
        s[AGAIN],
        s[FIRST],
        s[COPIED],
        s[COPIED_BYTES] / 1024.0,
        s[LEFT],
        s[APART],
        s[UNPLANNED],
        s[UNMADE]
    );
}
