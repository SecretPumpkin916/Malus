// SPDX-License-Identifier: GPL-3.0-only
//! # Kernel page-fault glue
//!
//! Implements demand mapping for the high-half window declared in
//! `pf_core`.  The CPU delivers #PF with an error code on the stack and the
//! faulting address in CR2; the assembly stub in `int_asm.rs` saves the full
//! `Context`, forwards both values here, and `iretq`s back to retry the
//! faulting instruction when we return true.
//!
//! Everything the handler touches is static and pre-allocated: a three-level
//! bottom table chain under PML4[511], a two-frame pool managed by
//! `pmm_core::Pmm`, and a counter block.  No allocator, no locks (interrupts
//! are off inside an interrupt gate), no stack-heavy work.

use crate::io;
use crate::pf_core::{self, Decision, Reject, Stats, DEMAND_BASE};
use crate::pmm_core::Pmm;
use crate::paging_core::{PRESENT, WRITABLE, pt_index};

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
            Decision::Reject(reason) => {
                log_reject(reason, cr2, error_code);
                false
            }
        }
    }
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
