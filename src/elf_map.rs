// SPDX-License-Identifier: GPL-3.0-only
//! # ELF segment -> page mapping plan — pure, host-testable
//!
//! `elf_core` parses an ELF into segments; `elf_loader` copied them into one
//! flat buffer.  This module does what a real exec path must: turn each
//! PT_LOAD into a set of page-aligned mapping tasks, honouring the difference
//! between `filesz` (bytes present in the file) and `memsz` (bytes the
//! process can touch, the tail of which is zero-filled .bss).
//!
//! No allocator, no page tables, no globals: the caller supplies everything
//! and executes the returned plan.  Tests here run on the host.

use crate::elf_core::Segment;

pub const PAGE: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Empty,
    TooManyPages,
    Overlap,
    EntryOutsideExec,
    Overflow,
}

/// One page the exec path must map.  `src_offset` is where in the ELF file
/// this page's bytes start; `file_bytes` says how many are real file content
/// (the rest of the page must be zero).  `zero_bytes` is the tail beyond
/// `filesz` up to `memsz`, which the loader must clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageTask {
    pub vaddr: u64,       // page-aligned destination
    pub src_offset: usize, // offset into ELF image
    pub file_bytes: usize, // bytes to copy from the file into this page
    pub zero_begin: usize, // offset within this page where zero-fill starts
    pub zero_end: usize,   // exclusive offset within this page
    pub writable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub tasks: [Option<PageTask>; 8],
    pub count: usize,
    pub entry: u64,
    pub pages: usize,
}

#[inline]
fn floor_page(v: u64) -> u64 { v & !(PAGE - 1) }
#[inline]
fn ceil_page(v: u64) -> u64 { (v + PAGE - 1) & !(PAGE - 1) }

/// Build a page-level mapping plan from a list of segments.
///
/// * `segs` — only the PT_LOAD segments, already parsed by `elf_core`.
/// * `entry` — ELF entry point, must fall inside a non-writable segment's
///   file-backed range (code), otherwise exec would jump into data or .bss.
///
/// Limits: 8 page tasks total (a deliberate small-kernel bound).  Segments
/// must not overlap in virtual memory — two PT_LOADs mapping the same page
/// with different permissions is ambiguous and refused.
pub fn plan(segs: &[Segment], entry: u64, max_pages: usize) -> Result<Plan, Error> {
    if segs.is_empty() { return Err(Error::Empty); }
    if max_pages > 8 { return Err(Error::Overflow); }

    let mut tasks: [Option<PageTask>; 8] = [None; 8];
    let mut count = 0usize;
    let mut entry_ok = false;

    for seg in segs {
        if seg.filesz > seg.memsz { return Err(Error::Overflow); }
        if seg.memsz == 0 { continue; }

        let start = floor_page(seg.vaddr);
        let end = ceil_page(seg.vaddr.saturating_add(seg.memsz as u64));
        if end <= start { return Err(Error::Overflow); }

        let mut cursor = start;
        while cursor < end {
            if count >= max_pages { return Err(Error::TooManyPages); }

            // Does this page already belong to another segment?
            if tasks[..count].iter().flatten().any(|t| t.vaddr == cursor) {
                return Err(Error::Overlap);
            }

            // File bytes that land in this page.
            let seg_file_end = seg.vaddr.saturating_add(seg.filesz as u64);
            let page_file_lo = cursor.max(seg.vaddr);
            let page_file_hi = seg_file_end.min(cursor + PAGE);
            let file_bytes = if page_file_hi > page_file_lo {
                (page_file_hi - page_file_lo) as usize
            } else { 0 };

            // Zero-fill: bytes between filesz and memsz in this page.
            let seg_mem_end = seg.vaddr.saturating_add(seg.memsz as u64);
            let page_zero_lo = cursor.max(seg_file_end);
            let page_zero_hi = seg_mem_end.min(cursor + PAGE);
            let zero_begin = if page_zero_hi > page_zero_lo {
                (page_zero_lo - cursor) as usize
            } else { 0 };
            let zero_end = if page_zero_hi > page_zero_lo {
                (page_zero_hi - cursor) as usize
            } else { 0 };

            let src_offset = if file_bytes > 0 {
                seg.offset
                    .checked_add((page_file_lo - seg.vaddr) as usize)
                    .ok_or(Error::Overflow)?
            } else { seg.offset };

            let task = PageTask {
                vaddr: cursor,
                src_offset,
                file_bytes,
                zero_begin,
                zero_end,
                writable: seg.writable,
            };
            if !seg.writable
                && entry >= seg.vaddr
                && entry < seg_file_end
                && entry >= task.vaddr
                && entry < task.vaddr + PAGE {
                entry_ok = true;
            }
            tasks[count] = Some(task);
            count += 1;
            cursor += PAGE;
        }
    }

    if !entry_ok { return Err(Error::EntryOutsideExec); }
    Ok(Plan { tasks, count, entry, pages: count })
}

/// How many bytes of a page must be cleared because they are beyond the
/// file-backed portion of their segment.  Convenience for the kernel glue.
pub const fn zero_span(task: &PageTask) -> usize {
    if task.zero_end > task.zero_begin { task.zero_end - task.zero_begin } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(vaddr: u64, filesz: usize, memsz: usize, writable: bool) -> Segment {
        Segment { offset: 0, vaddr, filesz, memsz, writable }
    }

    #[test]
    fn single_page_code_segment() {
        let s = seg(0x4000_0000, 16, 16, false);
        let p = plan(&[s], 0x4000_0008, 8).unwrap();
        assert_eq!(p.count, 1);
        assert_eq!(p.entry, 0x4000_0008);
        let t = p.tasks[0].unwrap();
        assert_eq!(t.vaddr, 0x4000_0000);
        assert_eq!(t.file_bytes, 16);
        assert_eq!(zero_span(&t), 0);
        assert!(!t.writable);
    }

    #[test]
    fn bss_tail_is_zero_filled() {
        // 16 file bytes, 64 total: bytes 16..64 must be cleared.
        // entry must live in a non-writable segment, so add a code page.
        let s = seg(0x4000_0000, 16, 64, true);
        let code = seg(0x4000_1000, 4, 4, false);
        let p = plan(&[s, code], 0x4000_1000, 8).unwrap();
        let t = p.tasks[0].unwrap();
        assert_eq!(t.file_bytes, 16);
        assert_eq!(t.zero_begin, 16);
        assert_eq!(t.zero_end, 64);
        assert_eq!(zero_span(&t), 48);
    }

    #[test]
    fn segment_crossing_a_page_boundary() {
        // 4096+32 bytes starting at a page -> two pages.
        let s = seg(0x4000_0000, 4128, 4128, false);
        let p = plan(&[s], 0x4000_0000, 8).unwrap();
        assert_eq!(p.count, 2);
        let a = p.tasks[0].unwrap();
        let b = p.tasks[1].unwrap();
        assert_eq!(a.vaddr, 0x4000_0000);
        assert_eq!(a.file_bytes, 4096);
        assert_eq!(b.vaddr, 0x4000_1000);
        assert_eq!(b.file_bytes, 32);
        assert_eq!(b.src_offset, 4096);
    }

    #[test]
    fn unaligned_segment_floor_and_ceil() {
        let s = seg(0x4000_0F00, 0x200, 0x200, false);
        let p = plan(&[s], 0x4000_0F00, 8).unwrap();
        assert_eq!(p.count, 2);
        let a = p.tasks[0].unwrap();
        assert_eq!(a.vaddr, 0x4000_0000);
        assert_eq!(a.file_bytes, 0x100);
        assert_eq!(a.src_offset, 0);
        let b = p.tasks[1].unwrap();
        assert_eq!(b.vaddr, 0x4000_1000);
        assert_eq!(b.file_bytes, 0x100);
        assert_eq!(b.src_offset, 0x100);
    }

    #[test]
    fn two_separate_segments() {
        let code = seg(0x4000_0000, 8, 8, false);
        let data = seg(0x4000_2000, 4, 4, true);
        let p = plan(&[code, data], 0x4000_0000, 8).unwrap();
        assert_eq!(p.count, 2);
        assert_eq!(p.tasks[0].unwrap().vaddr, 0x4000_0000);
        assert_eq!(p.tasks[1].unwrap().vaddr, 0x4000_2000);
    }

    #[test]
    fn overlapping_pages_rejected() {
        let a = seg(0x4000_0000, 8, 8, false);
        let b = seg(0x4000_0800, 8, 8, true);
        assert_eq!(plan(&[a, b], 0x4000_0000, 8), Err(Error::Overlap));
    }

    #[test]
    fn entry_in_writable_segment_rejected() {
        let data = seg(0x4000_0000, 32, 32, true);
        assert_eq!(plan(&[data], 0x4000_0000, 8), Err(Error::EntryOutsideExec));
    }

    #[test]
    fn entry_in_bss_rejected() {
        let s = seg(0x4000_0000, 8, 32, false);
        assert_eq!(plan(&[s], 0x4000_0010, 8), Err(Error::EntryOutsideExec));
    }

    #[test]
    fn empty_and_budget_limits() {
        assert_eq!(plan(&[], 0, 8), Err(Error::Empty));
        let s = seg(0x4000_0000, 8, 8, false);
        assert_eq!(plan(&[s], 0x4000_0000, 0), Err(Error::TooManyPages));
    }

    #[test]
    fn filesz_larger_than_memsz_rejected() {
        let s = seg(0x4000_0000, 64, 32, false);
        assert_eq!(plan(&[s], 0x4000_0000, 8), Err(Error::Overflow));
    }

    #[test]
    fn page_task_records_permissions() {
        let code = seg(0x4000_0000, 4, 4, false);
        let data = seg(0x4000_1000, 4, 4, true);
        let p = plan(&[code, data], 0x4000_0000, 8).unwrap();
        assert!(!p.tasks[0].unwrap().writable);
        assert!(p.tasks[1].unwrap().writable);
    }
}
