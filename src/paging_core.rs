// SPDX-License-Identifier: GPL-3.0-only
//! Pure page-table construction logic.
//!
//! No architecture registers, no physical memory: this module builds 4-level
//! page-table images in a caller-supplied buffer and answers permission
//! questions.  It compiles and tests on the host.  The glue in `paging.rs`
//! loads the result into CR3.
//!
//! Layout:
//!   - low half  (0x0000_0000_0000 - 0x0000_7fff_ffff): user, U/S=1
//!   - high half (0xffff_8000_0000_0000 +): kernel, U/S=0
//!   - kernel is identity-mapped at its link address (2 MiB) *and* at the
//!     canonical high address, so syscall entry works from either side.

pub const ENTRIES: usize = 512;
pub const PAGE: u64 = 4096;
pub const KERNEL_BASE: u64 = 0xFFFF_8000_0000_0000;
pub const USER_CODE: u64 = 0x0000_0000_0040_0000; // 4 MiB
pub const USER_STACK_TOP: u64 = 0x0000_0000_0070_0000; // 7 MiB

pub const PRESENT: u64 = 1 << 0;
pub const WRITABLE: u64 = 1 << 1;
pub const USER: u64 = 1 << 2;
pub const HUGE: u64 = 1 << 7; // PS on a PDPT entry = 1 GiB

/// Index of a virtual address at each paging level.
#[inline(always)]
pub const fn pml4_index(v: u64) -> usize {
    ((v >> 39) & 0x1FF) as usize
}
#[inline(always)]
pub const fn pdpt_index(v: u64) -> usize {
    ((v >> 30) & 0x1FF) as usize
}
#[inline(always)]
pub const fn pd_index(v: u64) -> usize {
    ((v >> 21) & 0x1FF) as usize
}
#[inline(always)]
pub const fn pt_index(v: u64) -> usize {
    ((v >> 12) & 0x1FF) as usize
}

/// Canonicalise an address: sign-extend bit 47.
#[inline(always)]
pub const fn canonical(v: u64) -> u64 {
    if v & (1 << 47) != 0 {
        v | 0xFFFF_8000_0000_0000
    } else {
        v & 0x0000_7FFF_FFFF_FFFF
    }
}

/// Add a 1 GiB identity page at the PDPT level of a table rooted at `pml4`.
/// `tables` is a flat array of 4096-byte frames; `frame[i]` is its physical
/// base.  Returns false on a malformed argument rather than writing OOB.
pub fn map_1gib(
    pml4: &mut [u64; ENTRIES],
    pdpt: &mut [u64; ENTRIES],
    pml4_phys: u64,
    pdpt_phys: u64,
    phys: u64,
    vaddr: u64,
    user: bool,
) -> bool {
    if phys & (0x4000_0000 - 1) != 0 || vaddr & (0x4000_0000 - 1) != 0 {
        return false;
    }
    let p4 = pml4_index(vaddr);
    let p3 = pdpt_index(vaddr);
    let mut flags = PRESENT | WRITABLE | HUGE;
    if user {
        flags |= USER;
    }
    pml4[p4] = pdpt_phys | PRESENT | WRITABLE;
    if user {
        pml4[p4] |= USER;
    }
    pdpt[p3] = phys | flags;
    let _ = pml4_phys;
    true
}

/// Map one 4 KiB page into a table set.  `pml4/pdpt/pd/pt` are the four levels;
/// their physical bases are needed for the child links.
pub fn map_4kib(
    pml4: &mut [u64; ENTRIES],
    pdpt: &mut [u64; ENTRIES],
    pd: &mut [u64; ENTRIES],
    pt: &mut [u64; ENTRIES],
    pdpt_phys: u64,
    pd_phys: u64,
    pt_phys: u64,
    phys: u64,
    vaddr: u64,
    user: bool,
) -> bool {
    if phys & (PAGE - 1) != 0 || vaddr & (PAGE - 1) != 0 {
        return false;
    }
    let p4 = pml4_index(vaddr);
    let p3 = pdpt_index(vaddr);
    let p2 = pd_index(vaddr);
    let p1 = pt_index(vaddr);

    let mut u = 0;
    if user {
        u = USER;
    }
    pml4[p4] = pdpt_phys | PRESENT | WRITABLE | u;
    pdpt[p3] = pd_phys | PRESENT | WRITABLE | u;
    pd[p2] = pt_phys | PRESENT | WRITABLE | u;
    pt[p1] = phys | PRESENT | WRITABLE | u;
    true
}

/// Is the given virtual address present and does it carry the requested
/// user/supervisor bit?  Walks the supplied single-level tables.
pub fn permits(
    pml4: &[u64; ENTRIES],
    pdpt: &[u64; ENTRIES],
    pd: &[u64; ENTRIES],
    pt: &[u64; ENTRIES],
    vaddr: u64,
    want_user: bool,
) -> bool {
    let e4 = pml4[pml4_index(vaddr)];
    if e4 & PRESENT == 0 {
        return false;
    }
    let e3 = pdpt[pdpt_index(vaddr)];
    if e3 & PRESENT == 0 {
        return false;
    }
    if e3 & HUGE != 0 {
        return (e3 & USER != 0) == want_user;
    }
    let e2 = pd[pd_index(vaddr)];
    if e2 & PRESENT == 0 {
        return false;
    }
    let e1 = pt[pt_index(vaddr)];
    (e1 & PRESENT != 0) && ((e4 & USER != 0) == want_user)
}

/// Build the ring-3 return frame (the `iretq` image) for a first entry into
/// user mode.  Order: RIP, CS, RFLAGS, RSP, SS — iretq pops all five when the
/// return crosses privilege levels.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserFrame {
    pub rip: u64,
    pub cs: u64,     // ring-3 code selector (RPL 3)
    pub rflags: u64, // IF set
    pub rsp: u64,    // ring-3 stack top
    pub ss: u64,     // ring-3 data selector (RPL 3)
}

impl UserFrame {
    pub const fn new(entry: u64, code: u64, stack: u64, data: u64) -> Self {
        Self {
            rip: entry,
            cs: code | 3,
            rflags: 0x202,
            rsp: stack,
            ss: data | 3,
        }
    }

    pub const fn size() -> usize {
        core::mem::size_of::<Self>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_extraction() {
        assert_eq!(pml4_index(0), 0);
        assert_eq!(pt_index(PAGE + 8), 1);
        assert_eq!(pd_index(2 * 1024 * 1024), 1);
    }

    #[test]
    fn canonicalisation_sign_extends() {
        assert_eq!(canonical(USER_CODE), USER_CODE);
        assert_eq!(canonical(KERNEL_BASE | 0x1234), KERNEL_BASE | 0x1234);
    }

    #[test]
    fn huge_page_map_and_permission() {
        let mut p4 = [0u64; ENTRIES];
        let mut p3 = [0u64; ENTRIES];
        let mut p2 = [0u64; ENTRIES];
        let mut p1 = [0u64; ENTRIES];
        assert!(map_1gib(&mut p4, &mut p3, 0x1000, 0x2000, 0, 0, false));
        assert!(permits(&p4, &p3, &p2, &p1, 0x1234, false));
        assert!(!permits(&p4, &p3, &p2, &p1, 0x1234, true));
    }

    #[test]
    fn four_kib_map_per_page_permissions() {
        let mut p4 = [0u64; ENTRIES];
        let mut p3 = [0u64; ENTRIES];
        let mut p2 = [0u64; ENTRIES];
        let mut p1 = [0u64; ENTRIES];
        assert!(map_4kib(&mut p4, &mut p3, &mut p2, &mut p1,
            0x2000, 0x3000, 0x4000, 0x5000, USER_CODE, true));
        assert!(permits(&p4, &p3, &p2, &p1, USER_CODE, true));
        assert!(!permits(&p4, &p3, &p2, &p1, USER_CODE, false));
        // Unmapped neighbour page.
        assert!(!permits(&p4, &p3, &p2, &p1, USER_CODE + PAGE, true));
    }

    #[test]
    fn misaligned_maps_rejected() {
        let mut p4 = [0u64; ENTRIES];
        let mut p3 = [0u64; ENTRIES];
        let mut p2 = [0u64; ENTRIES];
        let mut p1 = [0u64; ENTRIES];
        assert!(!map_1gib(&mut p4, &mut p3, 0, 0, 1, 0, false));
        assert!(!map_4kib(&mut p4, &mut p3, &mut p2, &mut p1,
            0, 0, 0, 1, USER_CODE, true));
    }

    #[test]
    fn user_frame_carries_ring3_selectors() {
        let f = UserFrame::new(0x400000, 0x08, 0x700000, 0x10);
        assert_eq!(f.cs, 0x0B);
        assert_eq!(f.ss, 0x13);
        assert_eq!(f.rflags, 0x202);
        assert_eq!(UserFrame::size(), 40);
    }
}
