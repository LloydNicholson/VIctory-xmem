//! The host side of `VICTORY_PIXEL_TRACE` (see
//! [`victory_shader::emit::pixel_trace`]): the buffer pixel programs note
//! their reads in, the frame label each list writes into it before it binds
//! it, and the notes read back once a frame (`victory_gpu::pixel_trace`).

// (The census reads are made by diagnostics builds only.)
#![cfg_attr(not(feature = "diagnostics"), allow(dead_code))]

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use victory_shader::emit::pixel_trace::{FRAME, HEAD, RECORD, RECORDS, SET_WORDS, SETS, STAMP};
use windows::Win32::Graphics::Direct3D12::*;

struct Trace {
    buffer: ID3D12Resource,
    words: usize,
    gpu: u64,
}

// SAFETY: the mapping lives as long as the process; reads are volatile.
unsafe impl Send for Trace {}
// SAFETY: as above.
unsafe impl Sync for Trace {}

fn trace() -> Option<&'static Trace> {
    static TRACE: OnceLock<Option<Trace>> = OnceLock::new();
    TRACE
        .get_or_init(|| {
            if !victory_shader::emit::pixel_trace::enabled() {
                return None;
            }
            let words = victory_shader::emit::pixel_trace::words();
            let (buffer, data) = crate::host::host()?.shared_buffer(u64::from(words) * 4)?;
            crate::host::name(&buffer, || "pixel trace".into());
            // SAFETY: the whole mapping, before any list uses it.
            unsafe { std::ptr::write_bytes(data, 0, words as usize * 4) };
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            tracing::info!(
                target: "victory_gpu::pixel_trace",
                points = ?victory_shader::emit::pixel_trace::points(),
                "pixel trace on"
            );
            Some(Trace {
                buffer,
                words: data as usize,
                gpu,
            })
        })
        .as_ref()
}

/// The buffer's address for the root UAV, the first time in a recording
/// after the list's frame label is written into it.
pub(crate) fn bind(list: &crate::host::HostList) -> Option<u64> {
    let t = trace()?;
    // (A key no texture's address can be.)
    if list.first_use(usize::MAX - 0x7ace) {
        list.keep(&t.buffer);
        let Ok(list2) = list.list.cast::<ID3D12GraphicsCommandList2>() else {
            return Some(t.gpu);
        };
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        SERIALS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(list.list.as_raw() as usize, serial);
        let label = [
            D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
                Dest: t.gpu + u64::from(FRAME) * 4,
                Value: crate::frame::current() as u32,
            },
            D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
                Dest: t.gpu + u64::from(STAMP) * 4,
                Value: serial,
            },
        ];
        // SAFETY: an open list; the buffer lives as long as the process,
        // and is in the common state at the start of every recording.
        unsafe {
            list.list.ResourceBarrier(&[crate::host::transition(
                &t.buffer,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list2.WriteBufferImmediate(label.len() as u32, label.as_ptr(), None);
            list.list.ResourceBarrier(&[crate::host::transition(
                &t.buffer,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }
    Some(t.gpu)
}

use windows::core::Interface;

/// Census clock: the next list serial (0: none), the serial each recording
/// list was given (by list), and per serial (ring) what it was sent with.
static SERIAL: AtomicU32 = AtomicU32::new(1);
static SERIALS: Mutex<Option<std::collections::HashMap<usize, u32>>> = Mutex::new(None);
const SENT_RING: usize = 1 << 16;
/// [serial, heaps' rounds done when sent, submission number, microseconds].
static SENT: Mutex<Vec<[u64; 4]>> = Mutex::new(Vec::new());

/// Per submission number (ring): [number, microseconds] when it was seen to
/// have finished on the card; and the last number noted.
static LANDED: Mutex<Vec<[u64; 2]>> = Mutex::new(Vec::new());
static LAST_LANDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Submissions up to `last` were seen finished now (census clock).
pub(crate) fn landed(last: u64) {
    if trace().is_none() || !victory_shader::emit::pixel_trace::census() {
        return;
    }
    let prev = LAST_LANDED.fetch_max(last, Ordering::Relaxed);
    if last <= prev {
        return;
    }
    let now = us();
    let mut ring = LANDED.lock().unwrap_or_else(|e| e.into_inner());
    if ring.is_empty() {
        ring.resize(SENT_RING, [0; 2]);
    }
    for n in prev.max(last.saturating_sub(SENT_RING as u64)) + 1..=last {
        ring[n as usize % SENT_RING] = [n, now];
    }
}

/// Microseconds since the first call (the census clock).
pub(crate) fn us() -> u64 {
    static EPOCH: OnceLock<crate::clock::Instant> = OnceLock::new();
    EPOCH.get_or_init(crate::clock::Instant::now).elapsed().as_micros() as u64
}

/// The lists `runs` go to the card as submission `number`, every round of
/// the heaps' records asked for before them done.
pub(crate) fn submitted(runs: &[&crate::host::HostList], number: u64) {
    if trace().is_none() || !victory_shader::emit::pixel_trace::census() {
        return;
    }
    let done = crate::descriptor::rounds_done();
    let now = us();
    let mut serials = SERIALS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(serials) = serials.as_mut() else { return };
    let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
    if sent.is_empty() {
        sent.resize(SENT_RING, [0; 4]);
    }
    for list in runs {
        if let Some(serial) = serials.remove(&(list.list.as_raw() as usize)) {
            sent[serial as usize % SENT_RING] = [u64::from(serial), done, number, now];
        }
    }
}

/// Once a frame: the notes written since the last read, logged.
pub(crate) fn drain(frame: u64) {
    static READ: AtomicU32 = AtomicU32::new(0);
    static ONE: Mutex<()> = Mutex::new(());
    let Some(t) = trace() else {
        return;
    };
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if victory_shader::emit::pixel_trace::census() {
        census(t, frame);
        return;
    }
    let words = t.words as *const u32;
    // SAFETY: inside the mapping; the GPU may be writing.
    let written = unsafe { words.read_volatile() };
    let read = READ.load(Ordering::Relaxed);
    let new = written.wrapping_sub(read);
    if new == 0 {
        return;
    }
    let skipped = new.saturating_sub(RECORDS);
    if skipped > 0 {
        tracing::warn!(target: "victory_gpu::pixel_trace", frame, skipped, "pixel trace notes overwritten before read");
    }
    let mut n = read.wrapping_add(skipped);
    let mut out = Vec::with_capacity(new.min(RECORDS) as usize * 32);
    while n != written {
        let at = (HEAD + (n & (RECORDS - 1)) * RECORD) as usize;
        for i in 0..RECORD as usize {
            // SAFETY: inside the mapping.
            let w = unsafe { words.add(at + i).read_volatile() };
            out.extend_from_slice(&w.to_le_bytes());
        }
        n = n.wrapping_add(1);
    }
    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    if let Some(file) = FILE.get_or_init(|| {
        let path = std::env::var("VICTORY_PIXEL_TRACE_FILE").ok()
            .unwrap_or_else(|| "pixel_trace.bin".into());
        std::fs::File::create(&path).ok().map(Mutex::new)
    }) {
        use std::io::Write;
        let _ = file.lock().unwrap_or_else(|e| e.into_inner()).write_all(&out);
    }
    READ.store(written, Ordering::Relaxed);
}

/// How long after a frame its sets are read (its lists have run by then).
const LAG: u64 = 5;

/// Per slot, over the last three frames read: bit 0 colour seen, bit 1 only
/// zero seen (2 bits a slot, three frames).
struct Census {
    /// [frame - 2, frame - 1, frame]: (colour bits, zero-only bits).
    last: std::collections::VecDeque<(u64, Vec<u32>, Vec<u32>)>,
    frames: u64,
    flashes: u64,
    late: u64,
}

/// `VICTORY_ZERO_CENSUS`: reads (and clears) the sets of frame
/// `frame - LAG`; logs slots that read colour, then only zero for one frame,
/// then colour again ("flash"), and slots whose first frame read only zero
/// and the next colour ("late").
fn census(t: &Trace, frame: u64) {
    static STATE: Mutex<Option<Census>> = Mutex::new(None);
    let Some(done) = frame.checked_sub(LAG) else { return };
    let words = t.words as *mut u32;
    let set = (done % u64::from(SETS)) as usize;
    let base = HEAD as usize + set * 2 * SET_WORDS as usize;
    let n = SET_WORDS as usize;
    let mut zero = vec![0u32; n];
    let mut colour = vec![0u32; n];
    for i in 0..n {
        // SAFETY: inside the mapping; no list of this frame runs any more.
        unsafe {
            zero[i] = words.add(base + i).read_volatile();
            colour[i] = words.add(base + n + i).read_volatile();
            words.add(base + i).write_volatile(0);
            words.add(base + n + i).write_volatile(0);
        }
    }
    // Only zero: zero seen and no colour.
    for (z, c) in zero.iter_mut().zip(&colour) {
        *z &= !c;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = state.get_or_insert_with(|| Census {
        last: Default::default(),
        frames: 0,
        flashes: 0,
        late: 0,
    });
    // A frame skipped (no present): start over.
    if st.last.back().is_some_and(|l| l.0 + 1 != done) {
        st.last.clear();
    }
    st.last.push_back((done, colour, zero));
    if st.last.len() > 3 {
        st.last.pop_front();
    }
    if st.last.len() < 3 {
        return;
    }
    st.frames += 1;
    let (a, b, c) = (&st.last[0], &st.last[1], &st.last[2]);
    let (mut flash, mut late) = (Vec::new(), Vec::new());
    let (mut read, mut only_zero) = (0u32, 0u32);
    for i in 0..n {
        read += (b.1[i] | b.2[i]).count_ones();
        only_zero += b.2[i].count_ones();
        let f = a.1[i] & b.2[i] & c.1[i];
        let l = !(a.1[i] | a.2[i]) & b.2[i] & c.1[i];
        for (bits, out) in [(f, &mut flash), (l, &mut late)] {
            let mut w = bits;
            while w != 0 {
                let k = w.trailing_zeros();
                out.push((i as u32) * 32 + k);
                w &= w - 1;
            }
        }
    }
    st.flashes += flash.len() as u64;
    st.late += late.len() as u64;
    // The list that read each late slot as zero, and when the slot was told
    // relative to that list's going to the card: rounds and microseconds.
    let stamps = victory_shader::emit::pixel_trace::stamps() as usize;
    let timing: Vec<Option<(u64, i64, i64, Option<i64>, Option<i64>)>> = {
        let sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
        let landed = LANDED.lock().unwrap_or_else(|e| e.into_inner());
        late.iter()
            .map(|&i| {
                // SAFETY: inside the mapping (one word a slot below 2^20).
                let serial = unsafe {
                    let at = words.add(stamps + i as usize);
                    let s = at.read_volatile();
                    at.write_volatile(0);
                    s
                };
                let s = sent.get(serial as usize % SENT_RING).filter(|s| serial != 0 && s[0] == u64::from(serial))?;
                let (round, at) = crate::descriptor::host::slot_told(i)?;
                // When the record naming it was written, and when the
                // submission was seen finished, after it was sent.
                let w = crate::descriptor::host::slot_written(i).map(|w| w as i64 - s[3] as i64);
                let d = landed
                    .get(s[2] as usize % SENT_RING)
                    .filter(|l| l[0] == s[2] && s[2] != 0)
                    .map(|l| l[1] as i64 - s[3] as i64);
                Some((s[2], round as i64 - s[1] as i64, at as i64 - s[3] as i64, w, d))
            })
            .collect()
    };
    if late.len() >= 20 {
        let known: Vec<&(u64, i64, i64, Option<i64>, Option<i64>)> = timing.iter().flatten().collect();
        // Written: before sent, while on the card, after it finished.
        let (mut w_before, mut w_flight, mut w_after, mut w_unknown) = (0, 0, 0, 0);
        for t in &known {
            match (t.3, t.4) {
                (Some(w), _) if w < 0 => w_before += 1,
                (Some(w), Some(d)) if w <= d => w_flight += 1,
                (Some(_), Some(_)) => w_after += 1,
                _ => w_unknown += 1,
            }
        }
        let mut landed_dt: Vec<i64> = known.iter().filter_map(|t| t.4).collect();
        landed_dt.sort_unstable();
        let before = known.iter().filter(|t| t.1 < 0).count();
        let mut dt: Vec<i64> = known.iter().map(|t| t.2).collect();
        dt.sort_unstable();
        tracing::info!(
            target: "victory_gpu::census",
            frame = b.0,
            lates = late.len(),
            known = known.len(),
            told_before_sent = before,
            told_after_sent = known.len() - before,
            dt_us_median = dt.get(dt.len() / 2).copied().unwrap_or(0),
            dt_us_min = dt.first().copied().unwrap_or(0),
            dt_us_max = dt.last().copied().unwrap_or(0),
            written_before_sent = w_before,
            written_on_card = w_flight,
            written_after_finished = w_after,
            written_unknown = w_unknown,
            finished_us_median = landed_dt.get(landed_dt.len() / 2).copied().unwrap_or(0),
            "zero census timing"
        );
    }
    let story = |slots: &[u32], times: Option<&[Option<(u64, i64, i64, Option<i64>, Option<i64>)>]>| -> String {
        let mut out = String::new();
        for (k, &i) in slots.iter().take(48).enumerate() {
            use std::fmt::Write;
            let ev = crate::descriptor::host::slot_events(i);
            let _ = write!(out, " {i}:");
            if ev.is_empty() {
                out.push('-');
            }
            // Oldest first; frames relative to the zero frame (+ after it).
            for (n, (f, code)) in ev.iter().rev().enumerate() {
                let _ = write!(
                    out,
                    "{}{}{:+}",
                    if n > 0 { "," } else { "" },
                    crate::descriptor::host::slot_code(*code),
                    *f as i64 - b.0 as i64
                );
            }
            // Its texture's host copy: made, let go for more levels, moved
            // out of a block, let go to empty a block, or for room or age;
            // frames relative to the zero frame, oldest first.
            match crate::records::texture_of_slot(i) {
                None => out.push_str(",tex?"),
                Some(texture) => {
                    let _ = write!(out, ",tex{}", if crate::resource::host_waits(texture as crate::object::This) { "W" } else { "H" });
                    for (f, code) in crate::resource::copy_events(texture).iter().rev() {
                        let what = match code {
                            1 => "made",
                            2 => "grown",
                            3 => "moved",
                            4 => "emptied",
                            5 => "idle",
                            6 => "freed",
                            7 => "waited",
                            _ => "?",
                        };
                        let _ = write!(out, ".{what}{:+}", *f as i64 - b.0 as i64);
                    }
                }
            }
            // Read in submission `s`; told `r` rounds and `t` us after it was sent.
            // Written `w` us after it was sent, finished `d` us after.
            if let Some(Some((s, r, t, w, d))) = times.and_then(|t| t.get(k)) {
                let _ = write!(out, ",sub{s}:r{r:+}:t{t:+}");
                match w {
                    Some(w) => { let _ = write!(out, ":w{w:+}"); }
                    None => out.push_str(":w?"),
                }
                match d {
                    Some(d) => { let _ = write!(out, ":d{d:+}"); }
                    None => out.push_str(":d?"),
                }
            }
        }
        out
    };
    if !flash.is_empty() || !late.is_empty() {
        tracing::info!(
            target: "victory_gpu::census",
            frame = b.0,
            "zero census stories: flash [{}] late [{}]",
            story(&flash, None),
            story(&late, Some(&timing))
        );
        tracing::info!(
            target: "victory_gpu::census",
            frame = b.0,
            read,
            only_zero,
            flash = ?&flash[..flash.len().min(48)],
            flashes = flash.len(),
            late = ?&late[..late.len().min(48)],
            lates = late.len(),
            "zero census"
        );
    }
    if st.frames % 300 == 0 {
        tracing::info!(
            target: "victory_gpu::census",
            frame = b.0,
            frames = st.frames,
            flashes = st.flashes,
            late = st.late,
            read,
            only_zero,
            "zero census so far"
        );
    }
}
