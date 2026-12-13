// SPDX-License-Identifier: GPL-3.0-only
//! # Kernel page-fault glue
//!
//! Implements demand mapping for two windows declared in `pf_core`: a
//! high-half supervisor window and a low-half ring-3 data window.  The CPU
//! delivers #PF with an error code on the stack and the faulting address in
//! CR2; the assembly stub in `int_asm.rs` saves the GPRs, forwards both
//! values here, and `iretq`s back to retry the faulting instruction when we
//! return true.
//!
//! Everything the handler touches is static and pre-allocated: a three-level
//! bottom table chain under PML4[256] for the kernel window, the boot user
//! page table for ring 3, two `Pmm`-managed frame pools, and a counter block.
//! No allocator, no locks (interrupts are off inside an interrupt gate), no
//! stack-heavy work.  With a valid TSS loaded (`tss::init`), a ring-3 fault
//! arrives on the ring-0 stack, so the same save/dispatch/iretq path serves
//! both privilege levels.

use crate::io;
use crate::pf_core::{self, Decision, Reject, Stats, DEMAND_BASE, PTE_COW};
use crate::pmm_core::Pmm;
use crate::paging_core::{PRESENT, WRITABLE, USER, pt_index};

// PMM permanently reserves frame 0, so we need one spare slot beyond the
// number of pages we intend to fault in.
const POOL_FRAMES: usize = pf_core::DEMAND_PAGES + 1;
const FRAME: u64 = 4096;

#[repr(C, align(4096))]
struct Table([u64; 512]);

impl Table {
    const fn zero() -> Self { Self([0; 512]) }
}

#[repr(C, align(4096))]
struct FramePool([u8; (POOL_FRAMES * 4096)]);

// PML4[511] -> pdpt -> pd -> pt.  The root itself is the boot PML4 already
// loaded into CR3; we only install the top link at runtime.
static mut DEMAND_PDPT: Table = Table::zero();
static mut DEMAND_PD: Table = Table::zero();
static mut DEMAND_PT: Table = Table::zero();
static mut POOL: FramePool = FramePool([0; POOL_FRAMES * 4096]);
static mut POOL_WORDS: [u64; 1] = [0; 1];
static mut PMM: Pmm = Pmm::new(POOL_FRAMES);
static mut STATS: Stats = Stats { mapped: 0, rejected: 0 };
static mut READY: bool = false;

// A second, independent frame pool for ring-3 demand pages.  Keeping it
// separate from the kernel window means a user fault can never consume a
// frame the kernel diagnostic demo has already handed out.
const USER_POOL_FRAMES: usize = pf_core::USER_DEMAND_PAGES + 1;

#[repr(C, align(4096))]
struct UserFramePool([u8; USER_POOL_FRAMES * 4096]);

static mut USER_POOL: UserFramePool = UserFramePool([0; USER_POOL_FRAMES * 4096]);
static mut USER_POOL_WORDS: [u64; 1] = [0; 1];
static mut USER_PMM: Pmm = Pmm::new(USER_POOL_FRAMES);
static mut USER_READY: bool = false;

// A third pool for copy-on-write.  One frame holds the shared original (two
// user VAs alias it read-only); a write allocates a fresh frame from here and
// leaves the original untouched so the other VA keeps the old view.
const COW_POOL_FRAMES: usize = 3;

#[repr(C, align(4096))]
struct CowFramePool([u8; COW_POOL_FRAMES * 4096]);

static mut COW_POOL: CowFramePool = CowFramePool([0; COW_POOL_FRAMES * 4096]);
static mut COW_POOL_WORDS: [u64; 1] = [0; 1];
static mut COW_PMM: Pmm = Pmm::new(COW_POOL_FRAMES);
static mut COW_READY: bool = false;
static mut COW_COPIES: u64 = 0;

/// Install the bottom tables once.  Safe to call repeatedly; the `READY`
/// guard makes later calls a no-op so a re-init cannot reset live mappings.
pub unsafe fn init() -> bool {
    if READY { return true; }
    extern "C" { static boot_pml4: u8; }
    let root = core::ptr::addr_of!(boot_pml4) as usize as *mut u64;

    let pdpt = core::ptr::addr_of!(DEMAND_PDPT) as usize as u64;
    let pd = core::ptr::addr_of!(DEMAND_PD) as usize as u64;
    let pt = core::ptr::addr_of!(DEMAND_PT) as usize as u64;

    // PML4 index 256 is the FIRST entry of the canonical high half
    // (0xFFFF_8000_0000_0000 >> 39 == 256); 511 is the very last page.
    // DEMAND_BASE leaves the lower three indices at zero.
    root.add(256).write(pdpt | PRESENT | WRITABLE);
    (*core::ptr::addr_of_mut!(DEMAND_PDPT)).0[0] = pd | PRESENT | WRITABLE;
    (*core::ptr::addr_of_mut!(DEMAND_PD)).0[0] = pt | PRESENT | WRITABLE;

    let pmm = core::ptr::addr_of_mut!(PMM);
    let words = core::ptr::addr_of_mut!(POOL_WORDS);
    if (*pmm).init(&mut *words).is_err() { return false; }

    READY = true;
    true
}

/// The runtime entry point called by `pf_entry`.  Returns true when the
/// fault was repaired and the instruction must be retried.
#[unsafe(no_mangle)]
pub extern "C" fn pf_dispatch(error_code: u64, cr2: u64) -> bool {
    let decision = pf_core::classify(cr2, error_code);
    unsafe {
        STATS.record(decision);
        match decision {
            Decision::DemandMap { page, write } => demand_map(page, write),
            Decision::UserDemandMap { page, write, user } => {
                user_demand_map(page, write, user)
            }
            Decision::CowWrite { page } => cow_copy(page),
            Decision::Reject(reason) => {
                log_reject(reason, cr2, error_code);
                false
            }
        }
    }
}

/// Fault in a ring-3 data page inside the low-half user window.
///
/// `paging::install_user_page()` has already built PDPT[1] -> user_pd ->
/// user_pt with U/S=1, so only the final PTE is missing.  We fill it from a
/// private frame pool, mark it present + user, and add WRITABLE only when the
/// #PF error code says the faulting access was a store.
unsafe fn user_demand_map(page: u64, write: bool, user: bool) -> bool {
    extern "C" { static mut user_pt: u8; }
    if !USER_READY {
        let pmm = core::ptr::addr_of_mut!(USER_PMM);
        let words = core::ptr::addr_of_mut!(USER_POOL_WORDS);
        if (*pmm).init(&mut *words).is_err() { return false; }
        USER_READY = true;
    }
    let pmm = core::ptr::addr_of_mut!(USER_PMM);
    let words = core::ptr::addr_of_mut!(USER_POOL_WORDS);
    let slot = match (*pmm).alloc(&mut *words, 0) {
        Some(s) => s,
        None => {
            io::raw_str("[pf]   user pool exhausted\n");
            return false;
        }
    };
    let pool = core::ptr::addr_of!(USER_POOL) as usize as u64;
    let phys = pool + (slot as u64) * FRAME;
    core::slice::from_raw_parts_mut(phys as *mut u8, FRAME as usize).fill(0);

    let idx = pt_index(page);
    let pt = core::ptr::addr_of_mut!(user_pt) as *mut u64;
    let mut flags = PRESENT;
    if write { flags |= WRITABLE; }
    if user { flags |= USER; }
    *pt.add(idx) = phys | flags;

    core::arch::asm!("invlpg [{0}]", in(reg) page, options(nostack));

    io::raw_str("[pf]   user mapped vaddr=");
    io::raw_u64(page);
    io::raw_str(" -> frame=");
    io::raw_u64(slot as u64);
    io::raw_str(" write=");
    io::raw_u64(write as u64);
    io::raw_byte(b'\n');
    true
}

/// Repair a copy-on-write store from ring 3.
///
/// The PTE at `page` is present + U/S=1 + read-only with the software COW bit
/// set, and two or more VAs point at the same source frame.  We allocate a
/// private frame, copy the whole 4 KiB, and rewrite *this* VA's PTE to the new
/// frame with WRITABLE and the COW bit cleared.  The other VAs still point at
/// the original frame, so the write is invisible to them -- real copy-on-write
/// semantics, enforced by the MMU and retried through `iretq`.
unsafe fn cow_copy(page: u64) -> bool {
    // The faulting page's PTE lives in the page table of the *active* space.
    // When a fork child (its own CR3) writes a shared COW page, the PTE to
    // rewrite is in that child's PT, not the boot user_pt.  Detect the active
    // space via CR3 and fall back to the boot PT for the legacy cow_demo.
    let active = crate::spaces::active_space();
    let old_pte = match active {
        Some(i) => crate::spaces::pte(i, page),
        None => {
            extern "C" { static mut user_pt: u8; }
            let pt = core::ptr::addr_of_mut!(user_pt) as *mut u64;
            *pt.add(pt_index(page))
        }
    };

    // Re-check the software bit: classification only used the error code and
    // address.  A store to a present page without COW is a genuine violation.
    if old_pte & PRESENT == 0 || old_pte & PTE_COW == 0 {
        io::raw_str("[pf]   cow: PTE lacks COW bit at vaddr=");
        io::raw_u64(page);
        io::raw_byte(b'\n');
        return false;
    }
    let old_phys = old_pte & 0x000F_FFFF_FFFF_F000;

    if !COW_READY {
        let pmm = core::ptr::addr_of_mut!(COW_PMM);
        let words = core::ptr::addr_of_mut!(COW_POOL_WORDS);
        if (*pmm).init(&mut *words).is_err() { return false; }
        COW_READY = true;
    }
    let pmm = core::ptr::addr_of_mut!(COW_PMM);
    let words = core::ptr::addr_of_mut!(COW_POOL_WORDS);
    let slot = match (*pmm).alloc(&mut *words, 0) {
        Some(s) => s,
        None => {
            io::raw_str("[pf]   cow pool exhausted\n");
            return false;
        }
    };
    let pool = core::ptr::addr_of!(COW_POOL) as usize as u64;
    let new_phys = pool + (slot as u64) * FRAME;
    core::ptr::copy_nonoverlapping(old_phys as *const u8, new_phys as *mut u8,
                                   FRAME as usize);

    // Preserve U/S and any other hardware flags; clear COW, add WRITABLE.
    let new_pte = new_phys | (old_pte & !PTE_COW & 0xFFF) | WRITABLE;
    let wrote = match active {
        Some(i) => crate::spaces::set_pte_in(crate::spaces::pt_frame(i), page, new_pte),
        None => {
            extern "C" { static mut user_pt: u8; }
            let pt = core::ptr::addr_of_mut!(user_pt) as *mut u64;
            *pt.add(pt_index(page)) = new_pte;
            true
        }
    };
    if !wrote {
        io::raw_str("[pf]   cow: active PT not found\n");
        return false;
    }
    COW_COPIES += 1;
    core::arch::asm!("invlpg [{0}]", in(reg) page, options(nostack));

    io::raw_str("[pf]   cow copied vaddr=");
    io::raw_u64(page);
    io::raw_str(" old=");
    io::raw_u64(old_phys);
    io::raw_str(" -> new=");
    io::raw_u64(new_phys);
    io::raw_str(" slot=");
    io::raw_u64(slot as u64);
    io::raw_byte(b'\n');
    true
}

/// Prepare the shared COW page for the `cow_demo`: two user VAs (page 7 and
/// page 8) point at one physical frame, both present + U/S=1 + read-only +
/// COW.  The source frame is filled with a recognisable word so ring 3 can
/// observe that the two views diverge after a write.
pub unsafe fn cow_setup(magic: u64) -> bool {
    extern "C" { static mut user_pt: u8; }
    if !COW_READY {
        let pmm = core::ptr::addr_of_mut!(COW_PMM);
        let words = core::ptr::addr_of_mut!(COW_POOL_WORDS);
        if (*pmm).init(&mut *words).is_err() { return false; }
        COW_READY = true;
    }
    let pmm = core::ptr::addr_of_mut!(COW_PMM);
    let words = core::ptr::addr_of_mut!(COW_POOL_WORDS);
    let slot = match (*pmm).alloc(&mut *words, 0) {
        Some(s) => s,
        None => return false,
    };
    let pool = core::ptr::addr_of!(COW_POOL) as usize as u64;
    let src = pool + (slot as u64) * FRAME;
    core::slice::from_raw_parts_mut(src as *mut u8, FRAME as usize).fill(0);
    core::ptr::write_volatile(src as *mut u64, magic);

    let pt = core::ptr::addr_of_mut!(user_pt) as *mut u64;
    let base = pf_core::USER_COW_BASE;
    let pte = src | PRESENT | USER | PTE_COW; // deliberately no WRITABLE
    *pt.add(pt_index(base)) = pte;
    *pt.add(pt_index(base + FRAME)) = pte; // second VA aliases the same frame
    core::arch::asm!("invlpg [{0}]", in(reg) base, options(nostack));
    core::arch::asm!("invlpg [{0}]", in(reg) base + FRAME, options(nostack));

    io::raw_str("[pf] cow setup: two VAs -> one frame=");
    io::raw_u64(src);
    io::raw_str(" magic=");
    io::raw_u64(magic);
    io::raw_byte(b'\n');
    true
}

/// Prepare a shared COW page inside an address space managed by `spaces`.
/// Allocates one frame from the COW pool, fills it with `magic`, and installs
/// it at `USER_COW_BASE` in `space`'s page table as present + user + COW,
/// deliberately read-only.  A later `fork` copies this PTE into the child, so
/// both spaces alias the same frame until one of them writes.
pub unsafe fn cow_setup_in_space(space: usize, magic: u64) -> bool {
    if !COW_READY {
        let pmm = core::ptr::addr_of_mut!(COW_PMM);
        let words = core::ptr::addr_of_mut!(COW_POOL_WORDS);
        if (*pmm).init(&mut *words).is_err() { return false; }
        COW_READY = true;
    }
    let pmm = core::ptr::addr_of_mut!(COW_PMM);
    let words = core::ptr::addr_of_mut!(COW_POOL_WORDS);
    let slot = match (*pmm).alloc(&mut *words, 0) {
        Some(s) => s,
        None => return false,
    };
    let pool = core::ptr::addr_of!(COW_POOL) as usize as u64;
    let src = pool + (slot as u64) * FRAME;
    core::slice::from_raw_parts_mut(src as *mut u8, FRAME as usize).fill(0);
    core::ptr::write_volatile(src as *mut u64, magic);

    let base = pf_core::USER_COW_BASE;
    let pte = src | PRESENT | USER | PTE_COW; // no WRITABLE
    if !crate::spaces::set_pte_in(crate::spaces::pt_frame(space), base, pte) {
        return false;
    }
    core::arch::asm!("invlpg [{0}]", in(reg) base, options(nostack));
    io::raw_str("[pf] fork cow page: space="); io::raw_u64(space as u64);
    io::raw_str(" frame="); io::raw_u64(src);
    io::raw_str(" magic="); io::raw_u64(magic);
    io::raw_byte(b'\n');
    true
}

/// Read both COW views from ring 0; used by the demo to prove divergence.
pub unsafe fn cow_peek(page: u64, offset: usize) -> u64 {
    core::ptr::read_volatile((page + offset as u64) as *const u64)
}

pub fn cow_copies() -> u64 {
    unsafe { COW_COPIES }
}

unsafe fn demand_map(page: u64, write: bool) -> bool {
    if !init() { return false; }
    let pmm = core::ptr::addr_of_mut!(PMM);
    let words = core::ptr::addr_of_mut!(POOL_WORDS);
    let slot = match (*pmm).alloc(&mut *words, 0) {
        Some(s) => s,
        None => {
            io::raw_str("[pf]   pool exhausted\n");
            return false;
        }
    };
    let pool = core::ptr::addr_of!(POOL) as usize as u64;
    let phys = pool + (slot as u64) * FRAME;

    // Clear the freshly handed-out frame so a first read is deterministic.
    let bytes = core::slice::from_raw_parts_mut(phys as *mut u8, FRAME as usize);
    bytes.fill(0);

    let idx = pt_index(page - DEMAND_BASE);
    let pt = core::ptr::addr_of_mut!(DEMAND_PT);
    let mut flags = PRESENT;
    if write { flags |= WRITABLE; }
    (*pt).0[idx] = phys | flags;

    // Single-page invalidate: the newly written PTE becomes visible to the
    // instruction we are about to retry with iretq.
    core::arch::asm!("invlpg [{0}]", in(reg) page, options(nostack));

    io::raw_str("[pf]   mapped vaddr=");
    io::raw_u64(page);
    io::raw_str(" -> frame=");
    io::raw_u64(slot as u64);
    io::raw_str(" write=");
    io::raw_u64(write as u64);
    io::raw_byte(b'\n');
    true
}

fn log_reject(reason: Reject, cr2: u64, ec: u64) {
    io::raw_str("[pf]   reject=");
    io::raw_u64(reason as u64);
    io::raw_str(" cr2=");
    io::raw_u64(cr2);
    io::raw_str(" ec=");
    io::raw_u64(ec);
    io::raw_byte(b'\n');
}

/// Terminal path for a #PF we refuse to repair.  Print the full diagnosis
/// and stop — retrying would just fault again in an infinite loop.
#[unsafe(no_mangle)]
pub extern "C" fn pf_unhandled(error_code: u64, cr2: u64) -> ! {
    io::raw_str("[pf] UNHANDLED cr2=");
    io::raw_u64(cr2);
    io::raw_str(" ec=");
    io::raw_u64(error_code);
    io::raw_str(" code=");
    let code = pf_core::Code(error_code);
    io::raw_u64(code.present() as u64);
    io::raw_u64(code.write() as u64);
    io::raw_u64(code.user() as u64);
    io::raw_u64(code.reserved() as u64);
    io::raw_u64(code.instruction() as u64);
    io::raw_byte(b'\n');
    loop {
        unsafe { core::arch::asm!("hlt", options(nostack)) };
    }
}

/// Console dump used by the demo after the fault storm.
pub fn dump_stats() {
    let s = unsafe { *core::ptr::addr_of!(STATS) };
    io::raw_str("[pf]   stats mapped=");
    io::raw_u64(s.mapped as u64);
    io::raw_str(" rejected=");
    io::raw_u64(s.rejected as u64);
    io::raw_byte(b'\n');
}

/// Read the mapped page back; used by the demo to prove the retry succeeded.
pub unsafe fn peek(offset: usize) -> u64 {
    core::ptr::read_volatile((DEMAND_BASE + offset as u64) as *const u64)
}

pub unsafe fn poke(offset: usize, value: u64) {
    core::ptr::write_volatile((DEMAND_BASE + offset as u64) as *mut u64, value);
}

/// End-to-end proof that #PF is really repaired and retried:
///   1. read page 0 — not present -> read mapping installed, instruction
///      re-executed, returns zero from the fresh frame;
///   2. write page 1 — not present -> write mapping installed, magic stored;
///   3. read page 1 again — no fault this time, magic still there;
///   4. read page 0 again — no second fault.
/// Any step that faults again would land in `pf_unhandled` and stop the boot.
pub fn demo() -> ! {
    // The demo bypasses start_preemption(), so the IDT is not installed yet.
    // Install the gates (pf_entry included) before the first intentional fault.
    unsafe { crate::idt::init() };
    io::raw_str("[pf] idt installed\n");
    io::raw_str("[pf] installing demand tables\n");
    if !unsafe { init() } {
        io::raw_str("[pf] init FAILED\n");
        loop { unsafe { core::arch::asm!("hlt", options(nostack)) }; }
    }
    io::raw_str("[pf] step1: read unmapped page0\n");
    let first = unsafe { peek(0) };
    io::raw_str("[pf]   retried read = ");
    io::raw_u64(first);
    io::raw_byte(b'\n');

    const MAGIC: u64 = 0xDEAD_BEEF_CAFE_1234;
    io::raw_str("[pf] step2: write unmapped page1\n");
    unsafe { poke(4096, MAGIC) };
    io::raw_str("[pf] step3: read page1 again\n");
    let back = unsafe { peek(4096) };
    io::raw_str("[pf]   value = ");
    io::raw_u64(back);
    io::raw_str(" ok=");
    io::raw_u64((back == MAGIC) as u64);
    io::raw_byte(b'\n');

    io::raw_str("[pf] step4: read page0 again (no fault expected)\n");
    let again = unsafe { peek(0) };
    io::raw_str("[pf]   value = ");
    io::raw_u64(again);
    io::raw_byte(b'\n');

    io::raw_str("[pf] verdict: ");
    io::raw_u64((first == 0 && back == MAGIC && again == 0) as u64);
    io::raw_byte(b'\n');
    dump_stats();
    io::raw_str("[pf] done\n");
    loop {
        unsafe { core::arch::asm!("hlt", options(nostack)) };
    }
}
