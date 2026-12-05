//! Title textures the card samples where the title put them
//! (`VICTORY_TEX_IN_PLACE=1`): console `SW_4KB_D` / `SW_64KB_D` BC 2D
//! textures, which GFX12 `4KB_2D` / `64KB_2D` address byte for byte
//! (`victory_formats::in_place`, `tests/gfx12_probe.rs`). A Vulkan image in
//! the forced mode (patched RADV, `radv_um.h`) is bound to the um mirror
//! heap's memory at the title's address and wrapped for D3D12 by vkd3d.
//! No host copy, no upload, no waiting: the slot is made when written.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use victory_formats::in_place::{self, Pick, Shape};
use victory_formats::texture::Dimension;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{GUID, HRESULT, Interface};

const IID_DEVICE_EXT1: GUID = GUID::from_u128(0x099a73fd_2199_4f45_bf48_0eb86f6fdb65);
const IID_INTEROP3: GUID = GUID::from_u128(0x22a70184_a6a4_4c24_bf97_7d6df9f12d8a);

// vtable slots (deps/vkd3d/include/vkd3d_device_vkd3d_ext.idl; IUnknown is 0..3)
const EXT_GET_VULKAN_HANDLES: usize = 3;
const EXT1_CREATE_BORROWED: usize = 10;
const INTEROP3_GET_HEAP_INFO: usize = 20;

type GetVulkanHandles = unsafe extern "system" fn(*mut c_void, *mut usize, *mut usize, *mut usize) -> HRESULT;
type CreateBorrowed =
    unsafe extern "system" fn(*mut c_void, *const D3D12_RESOURCE_DESC1, u64, *mut *mut c_void) -> HRESULT;
type GetHeapInfo = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u64, *mut u64, *mut u32) -> HRESULT;

#[repr(C)]
struct ImageCreateInfo {
    s_type: u32,
    next: *const c_void,
    flags: u32,
    image_type: u32,
    format: u32,
    extent: [u32; 3],
    mip_levels: u32,
    array_layers: u32,
    samples: u32,
    tiling: u32,
    usage: u32,
    sharing: u32,
    queue_family_count: u32,
    queue_families: *const u32,
    initial_layout: u32,
}

#[repr(C)]
#[derive(Default)]
struct MemoryRequirements {
    size: u64,
    alignment: u64,
    type_bits: u32,
}

type CreateImage = unsafe extern "system" fn(usize, *const ImageCreateInfo, *const c_void, *mut u64) -> i32;
type DestroyImage = unsafe extern "system" fn(usize, u64, *const c_void);
type ImageRequirements = unsafe extern "system" fn(usize, u64, *mut MemoryRequirements);
type BindImage = unsafe extern "system" fn(usize, u64, u64, u64) -> i32;
type GetDeviceProcAddr = unsafe extern "system" fn(usize, *const u8) -> *const c_void;

const STRUCTURE_IMAGE_CREATE_INFO: u32 = 14;
const IMAGE_TYPE_2D: u32 = 1;
const SAMPLE_COUNT_1: u32 = 1;
const TILING_OPTIMAL: u32 = 0;
const USAGE_TRANSFER_SRC: u32 = 0x1;
const USAGE_SAMPLED: u32 = 0x4;
const CREATE_MUTABLE_FORMAT: u32 = 0x8;

struct Vk {
    device: usize,
    ext1: usize,
    interop3: usize,
    create_image: CreateImage,
    destroy_image: DestroyImage,
    requirements: ImageRequirements,
    bind: BindImage,
}

/// Whether `VICTORY_TEX_IN_PLACE=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TEX_IN_PLACE"))
}

fn vk() -> Option<&'static Vk> {
    static VK: OnceLock<Option<Vk>> = OnceLock::new();
    VK.get_or_init(|| {
        let device = &crate::host::host()?.device;
        let mut ext1 = std::ptr::null_mut();
        let mut interop3 = std::ptr::null_mut();
        // SAFETY: COM queries on a live device.
        unsafe {
            device.query(&IID_DEVICE_EXT1, &mut ext1).ok().ok()?;
            device.query(&IID_INTEROP3, &mut interop3).ok().ok()?;
        }
        let (mut instance, mut physical, mut vk_device) = (0usize, 0usize, 0usize);
        // SAFETY: slot 3 of ID3D12DeviceExt is GetVulkanHandles.
        unsafe {
            let get: GetVulkanHandles = method(ext1, EXT_GET_VULKAN_HANDLES);
            get(ext1, &mut instance, &mut physical, &mut vk_device).ok().ok()?;
        }
        let proc_addr: GetDeviceProcAddr = crate::um::vulkan_symbol(c"vkGetDeviceProcAddr")?;
        let load = |name: &std::ffi::CStr| {
            // SAFETY: a live device and a NUL-terminated name.
            let at = unsafe { proc_addr(vk_device, name.as_ptr().cast()) };
            (!at.is_null()).then_some(at)
        };
        // SAFETY: each pointer is the named entry point with the declared signature.
        let v = unsafe {
            Vk {
                device: vk_device,
                ext1: ext1 as usize,
                interop3: interop3 as usize,
                create_image: std::mem::transmute(load(c"vkCreateImage")?),
                destroy_image: std::mem::transmute(load(c"vkDestroyImage")?),
                requirements: std::mem::transmute(load(c"vkGetImageMemoryRequirements")?),
                bind: std::mem::transmute(load(c"vkBindImageMemory")?),
            }
        };
        tracing::info!(target: "victory_gpu::tex_in_place", "textures in place: on");
        Some(v)
    })
    .as_ref()
    .or_else(|| {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(target: "victory_gpu::tex_in_place", "textures in place: vkd3d's Vulkan handles not reached; every texture keeps its host copy");
        });
        None
    })
}

/// # Safety
/// `this` is a live COM object whose vtable has a method of type `T` at `slot`.
unsafe fn method<T: Copy>(this: *mut c_void, slot: usize) -> T {
    // SAFETY: as the caller promises.
    unsafe {
        let table = *(this as *const *const usize);
        std::mem::transmute_copy(&*table.add(slot))
    }
}

/// What was decided for a candidate texture ([`in_place::candidate`]
/// only: the rest never reach the map).
#[derive(Clone, Copy)]
enum Made {
    /// A raw `ID3D12Resource` we keep a reference to forever.
    Texture(usize),
    /// Never in place (the driver or vkd3d said no, or its view could not
    /// be made on it): the host copy serves it.
    Refused,
    /// Not now (its memory not on the card yet): asked again from the next
    /// frame on.
    Later(u64),
}

static MADE: Mutex<Option<HashMap<(u64, [u32; 14]), Made>>> = Mutex::new(None);
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3]; // made, refused, later

fn key(address: u64, desc: &[u32; 14]) -> (u64, [u32; 14]) {
    in_place::key(address, desc)
}

/// Whether an in-place texture exists for this placed texture already.
pub(crate) fn known(address: u64, desc: &[u32; 14]) -> bool {
    on() && in_place::candidate(desc)
        && MADE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| m.get(&key(address, desc)).copied())
            .is_some_and(|made| matches!(made, Made::Texture(_)))
}

/// The in-place texture for this placed texture cannot serve it (its view
/// could not be made on it): from now on its host copy does. The resource
/// itself is kept (views made on it earlier may still be in slots).
pub(crate) fn give_up(address: u64, desc: &[u32; 14]) {
    if let Some(map) = MADE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        map.insert(key(address, desc), Made::Refused);
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
        tracing::warn!(target: "victory_gpu::tex_in_place", address = format_args!("{address:#x}"), "in-place texture given up: its view could not be made on it");
    }
}

/// Distinct placed textures asked about, and per [`in_place::Miss`] and BC
/// or not: how many and their texels (first level). Fits are split by
/// whether a GPU copy wrote them (those keep their host copy).
struct Misses {
    seen: std::collections::HashSet<(u64, [u32; 14])>,
    by: HashMap<(in_place::Miss, bool, bool), (u64, u64)>,
    logged_ms: u64,
}

static MISSES: Mutex<Option<Misses>> = Mutex::new(None);

/// Counts a placed texture once by why it is (not) in place; once a minute
/// logs the table, largest first ("in-place misses").
fn note_miss(address: u64, desc: &[u32; 14], copied: bool) {
    let k = key(address, desc);
    let mut m = MISSES.lock().unwrap_or_else(|e| e.into_inner());
    let m = m.get_or_insert_with(|| Misses {
        seen: Default::default(),
        by: HashMap::new(),
        logged_ms: crate::host::now_ms(),
    });
    if !m.seen.insert(k) {
        return;
    }
    let (why, bc) = in_place::miss(desc);
    let e = m.by.entry((why, bc, copied)).or_default();
    e.0 += 1;
    e.1 += u64::from(desc[4]) * u64::from(desc[6]);
    let now = crate::host::now_ms();
    if now.saturating_sub(m.logged_ms) >= 60_000 {
        m.logged_ms = now;
        let mut rows: Vec<_> = m.by.iter().collect();
        rows.sort_by(|a, b| b.1.0.cmp(&a.1.0));
        let table: Vec<String> = rows
            .iter()
            .map(|((why, bc, copied), (n, texels))| {
                format!(
                    "{why:?}{}{}: {n} ({} Mtexels)",
                    if *bc { " BC" } else { " not BC" },
                    if *copied { " GPU-copied" } else { "" },
                    texels >> 20
                )
            })
            .collect();
        tracing::info!(
            target: "victory_gpu::tex_in_place",
            textures = m.seen.len(),
            "in-place misses, distinct placed textures since the start by why: {}",
            table.join("; ")
        );
    }
}

/// The in-place texture for a placed texture, made on first ask.
pub(crate) fn resource(address: u64, desc: &[u32; 14]) -> Option<ID3D12Resource> {
    if !on() || address == 0 {
        return None;
    }
    let candidate = in_place::candidate(desc);
    // Textures the host GPU copied into hold what the copies wrote in their
    // host copies only, not in title memory (`VICTORY_PLACED_COPIED`).
    let copied = candidate && crate::texture::has_copy_origin(address, desc);
    note_miss(address, desc, copied);
    if !candidate || copied {
        return None;
    }
    let k = key(address, desc);
    let frame = crate::frame::current();
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let map = made.get_or_insert_with(HashMap::new);
    match map.get(&k) {
        Some(Made::Texture(raw)) => {
            let raw = *raw as *mut c_void;
            // SAFETY: a resource we keep a reference to forever.
            return unsafe { ID3D12Resource::from_raw_borrowed(&raw) }.cloned();
        }
        Some(Made::Refused) => return None,
        Some(Made::Later(at)) if *at == frame => return None,
        _ => {}
    }
    let out = make(address, &k.1);
    let (made, counter) = match &out {
        Ok(r) => (Made::Texture(r.clone().into_raw() as usize), 0),
        Err(Later) => (Made::Later(frame), 2),
        Err(Never) => (Made::Refused, 1),
    };
    let first_time = !map.contains_key(&k);
    map.insert(k, made);
    if first_time || counter == 0 {
        let n = COUNTS[counter].fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                target: "victory_gpu::tex_in_place",
                made = COUNTS[0].load(Ordering::Relaxed),
                refused = COUNTS[1].load(Ordering::Relaxed),
                later = COUNTS[2].load(Ordering::Relaxed),
                "textures in place"
            );
        }
    }
    out.ok()
}

/// Why a candidate is not in place.
enum No {
    /// For good: the host copy serves it.
    Never,
    /// Its memory is not on the card yet: asked again next frame.
    Later,
}
use No::{Later, Never};

fn shape(desc: &[u32; 14]) -> Shape {
    // `ResourceDesc` (resource.rs:87, `#[repr(C)]`) as words: dimension 0,
    // pad 1, alignment 2-3, width 4-5, height 6, depth_or_array | mips << 16 7,
    // format 8, sample_count 9, sample_quality 10, layout 11, flags 12, pad 13.
    // Only 2D can be in place; anything else just has to make `pick` refuse.
    Shape {
        dimension: if desc[0] == 3 { Dimension::Tex2d } else { Dimension::Tex3d },
        width: desc[4],
        height: desc[6],
        depth_or_array: desc[7] & 0xffff,
        mips: desc[7] >> 16,
        format: desc[8],
        samples: desc[9],
        layout: desc[11],
        flags: desc[12],
    }
}

fn refuse(address: u64, why: &str) -> Result<ID3D12Resource, No> {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
        tracing::warn!(target: "victory_gpu::tex_in_place", address = format_args!("{address:#x}"), why, "texture not in place");
    }
    Err(Never)
}

fn make(address: u64, desc: &[u32; 14]) -> Result<ID3D12Resource, No> {
    let s = shape(desc);
    let Pick { mode, vk_format, typeless, mips, size, alignment } = in_place::pick(&s).ok_or(Never)?;
    let vk = vk().ok_or(Never)?;
    if !address.is_multiple_of(alignment) {
        return refuse(address, "address not aligned to the layout");
    }
    // (Not mirrored yet, or not all of it on the card: again next frame.)
    let Some((heap, offset)) = crate::um::heap_at(address, size) else {
        return Err(Later);
    };
    let (mut memory, mut heap_offset, mut memory_type) = (0u64, 0u64, 0u32);
    // SAFETY: slot 20 of ID3D12DXVKInteropDevice3 is GetVulkanHeapInfo; a live heap.
    let got = unsafe {
        let info: GetHeapInfo = method(vk.interop3 as *mut c_void, INTEROP3_GET_HEAP_INFO);
        info(vk.interop3 as *mut c_void, heap.as_raw(), &mut memory, &mut heap_offset, &mut memory_type)
    };
    if got.is_err() || memory == 0 {
        return refuse(address, "no Vulkan memory behind the mirror heap");
    }
    let info = ImageCreateInfo {
        s_type: STRUCTURE_IMAGE_CREATE_INFO,
        next: std::ptr::null(),
        flags: CREATE_MUTABLE_FORMAT | in_place::force_flag(mode),
        image_type: IMAGE_TYPE_2D,
        format: vk_format,
        extent: [s.width, s.height, 1],
        mip_levels: mips,
        array_layers: 1,
        samples: SAMPLE_COUNT_1,
        tiling: TILING_OPTIMAL,
        usage: USAGE_SAMPLED | USAGE_TRANSFER_SRC,
        sharing: 0,
        queue_family_count: 0,
        queue_families: std::ptr::null(),
        initial_layout: 0,
    };
    let mut image = 0u64;
    // SAFETY: vkd3d's live device; a filled create info.
    if unsafe { (vk.create_image)(vk.device, &info, std::ptr::null(), &mut image) } != 0 {
        return refuse(address, "vkCreateImage failed");
    }
    let mut req = MemoryRequirements::default();
    // SAFETY: the image just made.
    unsafe { (vk.requirements)(vk.device, image, &mut req) };
    let at = heap_offset + offset;
    let why = if req.size != size {
        Some("driver size differs from the console size (driver not patched?)")
    } else if req.alignment == 0 || !at.is_multiple_of(req.alignment) {
        Some("title address not aligned for the driver")
    } else if req.type_bits & (1 << memory_type) == 0 {
        Some("mirror memory type not allowed for images")
    } else {
        None
    };
    // SAFETY: the image and memory are live; offset checked above.
    let bound = why.is_none() && unsafe { (vk.bind)(vk.device, image, memory, at) } == 0;
    if !bound {
        // SAFETY: the image is ours and unused.
        unsafe { (vk.destroy_image)(vk.device, image, std::ptr::null()) };
        tracing::info!(target: "victory_gpu::tex_in_place", driver_size = req.size, size, alignment = req.alignment, at, "refused");
        return refuse(address, why.unwrap_or("vkBindImageMemory failed"));
    }
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(s.width),
        Height: s.height,
        DepthOrArraySize: 1,
        MipLevels: mips as u16,
        Format: DXGI_FORMAT(typeless as i32),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        SamplerFeedbackMipRegion: Default::default(),
    };
    let mut out = std::ptr::null_mut();
    // SAFETY: slot 10 of ID3D12DeviceExt1 is CreateResourceFromBorrowedHandle;
    // the image is bound and lives as long as the resource (never destroyed).
    let hr = unsafe {
        let create: CreateBorrowed = method(vk.ext1 as *mut c_void, EXT1_CREATE_BORROWED);
        create(vk.ext1 as *mut c_void, &desc1, image, &mut out)
    };
    if hr.is_err() || out.is_null() {
        // SAFETY: the image is ours and unused.
        unsafe { (vk.destroy_image)(vk.device, image, std::ptr::null()) };
        return refuse(address, "CreateResourceFromBorrowedHandle failed");
    }
    // SAFETY: an owned reference returned by vkd3d.
    let resource = unsafe { ID3D12Resource::from_raw(out) };
    crate::host::name(&resource, || format!("title texture in place {address:#x} {mode:?}"));
    Ok(resource)
}
