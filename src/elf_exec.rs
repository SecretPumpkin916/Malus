// SPDX-License-Identifier: GPL-3.0-only
//! # Kernel ELF exec — install PT_LOAD segments as real pages
//!
//! Unlike the old flat `elf_loader::load`, this path gives every segment its
//! own physical frame(s) and maps them at the segment's own virtual address
//! with the right permissions.  `elf_map` produces the page-level plan; this
//! module executes it against a `Space` page table and a small PMM frame pool.
//!
//! The exec path installs mappings into a space that is not currently active
//! (or reloads CR3 afterwards), so no per-page `invlpg` is needed here.

use crate::elf_core::{self, Segment};
use crate::elf_map::{self, PageTask, PAGE};
use crate::pmm_core::Pmm;
use crate::spaces::Space;

const POOL_FRAMES: usize = 9; // 8 page tasks + PMM's reserved frame 0

#[repr(C, align(4096))]
struct FramePool([u8; POOL_FRAMES * 4096]);

static mut POOL: FramePool = FramePool([0; POOL_FRAMES * 4096]);
static mut POOL_WORDS: [u64; 1] = [0; 1];
static mut PMM: Pmm = Pmm::new(POOL_FRAMES);
static mut INITIALISED: bool = false;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Core(elf_core::Error),
    Map(elf_map::Error),
    NoFrames,
    MapFailed,
}

impl From<elf_core::Error> for Error {
    fn from(e: elf_core::Error) -> Self { Error::Core(e) }
}
impl From<elf_map::Error> for Error {
    fn from(e: elf_map::Error) -> Self { Error::Map(e) }
}

impl Error {
    pub const fn code(self) -> u64 {
        match self {
            Error::Core(e) => 0x100 + e as u64,
            Error::Map(e) => 0x200 + e as u64,
            Error::NoFrames => 3,
            Error::MapFailed => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedExec {
    pub entry: u64,
    pub pages: usize,
    pub bytes: usize,
}

unsafe fn ensure_init() {
    if INITIALISED { return; }
    let pmm = core::ptr::addr_of_mut!(PMM);
    let words = core::ptr::addr_of_mut!(POOL_WORDS);
    let _ = (*pmm).init(&mut *words);
    INITIALISED = true;
}

/// Parse, plan and install an ELF image into `space`.
///
/// `image` is the raw ELF bytes.  Each planned page gets a fresh frame from
/// the static pool, is mapped U/S=1 (W/R only if the segment says so), then
/// receives its file bytes followed by a zero-fill of the bss tail.
pub unsafe fn load_into_space(
    space: &mut Space,
    image: &[u8],
    max_pages: usize,
) -> Result<LoadedExec, Error> {
    ensure_init();
    let header = elf_core::parse_header(image)?;
    let segs = elf_core::load_segments(image, 8)?;
    let present: [Segment; 8] = core::array::from_fn(|i| {
        segs[i].unwrap_or(Segment { offset: 0, vaddr: 0, filesz: 0, memsz: 0, writable: false })
    });
    let real: core::ops::Range<usize> = 0..segs.iter().position(|s| s.is_none()).unwrap_or(8);
    let plan = elf_map::plan(&present[real], header.entry, max_pages)?;

    let pmm = core::ptr::addr_of_mut!(PMM);
    let words = core::ptr::addr_of_mut!(POOL_WORDS);
    let pool = core::ptr::addr_of!(POOL) as usize as u64;
    let mut total = 0usize;

    for slot in plan.tasks.iter().take(plan.count).flatten() {
        let task: PageTask = *slot;
        let frame = (*pmm).alloc(&mut *words, 0).ok_or(Error::NoFrames)?;
        let phys = pool + (frame as u64) * 4096;

        // Start clean: bss and page padding must be zero even if the frame
        // was previously used by another program image.
        let dst = core::slice::from_raw_parts_mut(phys as *mut u8, 4096);
        dst.fill(0);

        if task.file_bytes > 0 {
            let src_end = task.src_offset.checked_add(task.file_bytes)
                .ok_or(Error::Map(elf_map::Error::Overflow))?;
            if src_end > image.len() {
                return Err(Error::Core(elf_core::Error::SegmentOutOfBounds));
            }
            dst[..task.file_bytes].copy_from_slice(&image[task.src_offset..src_end]);
        }
        let z = elf_map::zero_span(&task);
        if z > 0 {
            dst[task.zero_begin..task.zero_end].fill(0);
        }
        total += task.file_bytes + z;

        if !space.map_user_page(task.vaddr, phys, task.writable) {
            return Err(Error::MapFailed);
        }
    }

    Ok(LoadedExec { entry: plan.entry, pages: plan.count, bytes: total })
}

/// Console summary used by the demo.  Kept out of the pure modules.
pub fn report(r: LoadedExec) {
    crate::io::raw_str("[exec] entry=");
    crate::io::raw_u64(r.entry);
    crate::io::raw_str(" pages=");
    crate::io::raw_u64(r.pages as u64);
    crate::io::raw_str(" bytes=");
    crate::io::raw_u64(r.bytes as u64);
    crate::io::raw_byte(b'\n');
}
