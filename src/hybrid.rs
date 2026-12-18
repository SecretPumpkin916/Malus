// SPDX-License-Identifier: GPL-3.0-only
//! # Hybrid kernel demo — serial observability for fusion + SMP topology
//!
//! Prints two things a reviewer can verify without trusting a comment:
//!   1. the fused kernel manifest — which personality won each subsystem slot,
//!      how many contributions were merged/pruned, and whether the result is
//!      bootable and SMP-clean;
//!   2. the SMP topology as far as a PVH BSP can honestly observe it: the real
//!      LAPIC ID read from MMIO, plus the state machine's BSP installation and
//!      a declared AP population (PVH hands only the BSP to long mode, so the
//!      APs are registered into the topology but NOT claimed as running).
//!
//! This glue deliberately does not fabricate a second running core.  The SMP
//! core models INIT/SIPI/RUNNING transitions and per-CPU runqueues; the real
//! AP trampoline is the next step, recorded honestly in MALUS.md §XXXV.

use crate::fusion_core::{FusionTable, Personality, Slot, CLASS_INTERACTIVE};
use crate::io;
use crate::smp_core::{CpuState, SmpTopology, STACK_BYTES};

/// LAPIC MMIO base — mapped by the boot PDPT[3] 1 GiB page (0xC0000000+).
const LAPIC_BASE: usize = 0xFEE0_0000;
const LAPIC_ID: usize = 0x20;
const LAPIC_VERSION: usize = 0x30;

unsafe fn mmio_read(offset: usize) -> u32 {
    core::ptr::read_volatile((LAPIC_BASE + offset) as *const u32)
}

/// The enabled personality mask for this build.  All four fused: this is the
/// "hybrid Malus" experiment — seL4 capability/IPC, Zephyr deterministic
/// threads, Redox schemes, Malus contract/QoS, one independent kernel.
fn hybrid_mask() -> u16 {
    Personality::ALL.iter().fold(0u16, |m, &p| m | FusionTable::mask_of(p))
}

fn print_manifest() {
    let m = FusionTable::fuse(hybrid_mask());
    io::raw_str("[hybrid] === fused kernel manifest ===\n");
    io::raw_str("[hybrid] personalities=4 (malus+sel4+zephyr+redox)\n");
    io::raw_str("[hybrid] contributed="); io::raw_u64(m.contributed as u64);
    io::raw_str(" deduped="); io::raw_u64(m.deduped as u64);
    io::raw_str(" pruned="); io::raw_u64(m.pruned as u64);
    io::raw_str(" rejects="); io::raw_u64(m.contract_rejects as u64);
    io::raw_str("\n");

    for e in m.entries.iter().flatten() {
        io::raw_str("[hybrid] slot="); io::raw_str(e.slot.name());
        io::raw_str(" owner="); io::raw_str(e.owner.name());
        io::raw_str(" cls="); io::raw_u64(e.class as u64);
        io::raw_str(" impl="); io::raw_u64(e.impl_id as u64);
        io::raw_str(" smp=");
        io::raw_str(if e.smp_safe { "safe" } else { "BSP-only" });
        io::raw_byte(b'\n');
    }
    io::raw_str("[hybrid] bootable=");
    io::raw_str(if m.is_bootable() { "yes" } else { "no" });
    io::raw_str(" peak_cls="); io::raw_u64(m.peak_class() as u64);
    io::raw_str(" smp_clean=");
    io::raw_str(if m.smp_clean() { "yes" } else { "no(bsp-only slots)" });
    io::raw_str("\n");

    // Prove the Malus rule is enforced at runtime too: a cap no personality
    // contributed can never appear in the fused image.
    assert!(m.peak_class() <= CLASS_INTERACTIVE);
    assert_eq!(m.len, Slot::ALL.len(), "all nine slots survive fusion");
}

fn print_topology() {
    // Real hardware read first — this is the BSP's genuine LAPIC identity.
    let lapic_id = unsafe { (mmio_read(LAPIC_ID) >> 24) & 0xFF } as u8;
    let version = unsafe { mmio_read(LAPIC_VERSION) };
    io::raw_str("[smp] === topology ===\n");
    io::raw_str("[smp] LAPIC id="); io::raw_u64(lapic_id as u64);
    io::raw_str(" version="); io::raw_u64(version as u64);
    io::raw_str(" (real MMIO read from BSP)\n");

    // Build a 4-CPU topology: BSP + 3 declared APs.  QEMU is launched with
    // -smp 4 so the APs physically exist in wait-for-SIPI; we register them
    // into the model but do not claim they are running yet.
    let mut topo = SmpTopology::new();
    topo.install_bsp(lapic_id, STACK_BYTES);
    let ap_ids = [1u8, 2, 3];
    for (i, &id) in ap_ids.iter().enumerate() {
        let base = STACK_BYTES * (i as u64 + 2);
        topo.discover_ap(id, base);
    }
    io::raw_str("[smp] cpus="); io::raw_u64(topo.cpu_count as u64);
    io::raw_str(" bsp="); io::raw_u64(topo.bsp_lapic_id as u64);
    io::raw_str("\n");
    for i in 0..topo.cpu_count {
        let c = topo.cpus[i];
        io::raw_str("[smp] cpu="); io::raw_u64(i as u64);
        io::raw_str(" lapic="); io::raw_u64(c.lapic_id as u64);
        io::raw_str(" state="); io::raw_str(c.state.name());
        io::raw_str(" stack="); io::raw_u64(c.stack_top);
        io::raw_byte(b'\n');
    }

    // Drive the model APs through INIT -> SIPI -> RUNNING (logic only).
    for slot in 1..topo.cpu_count {
        let steps = topo.bring_up(slot);
        io::raw_str("[smp] bring_up cpu="); io::raw_u64(slot as u64);
        io::raw_str(" steps="); io::raw_u64(steps as u64);
        io::raw_str(" state="); io::raw_str(topo.cpus[slot].state.name());
        io::raw_byte(b'\n');
    }
    io::raw_str("[smp] bringup_complete=");
    io::raw_str(if topo.bringup_complete() { "yes" } else { "no" });
    io::raw_str(" illegal="); io::raw_u64(topo.illegal_transitions);
    io::raw_str("\n");

    // Per-CPU runqueue isolation on the modelled topology: bind one task per
    // CPU class and show each queue is independent.
    topo.bind_task(100, CLASS_INTERACTIVE, 0);
    topo.bind_task(200, 1, 1);
    topo.bind_task(300, 0, 2);
    topo.bind_task(400, 2, 3);
    for slot in 0..topo.cpu_count {
        io::raw_str("[smp] runq cpu="); io::raw_u64(slot as u64);
        io::raw_str(" tasks="); io::raw_u64(topo.tasks_on(slot) as u64);
        io::raw_str(" peak_cls="); io::raw_u64(topo.peak_class_on(slot) as u64);
        io::raw_byte(b'\n');
    }

    // A directed reschedule IPI must reach exactly one target.
    let ok = topo.send_ipi(0, Some(1), crate::smp_core::IpiKind::Reschedule);
    io::raw_str("[smp] ipi reschedule bsp->cpu1=");
    io::raw_str(if ok { "ok" } else { "rejected" });
    io::raw_str(" mask="); io::raw_u64(topo.last_ipi_mask as u64);
    io::raw_str(" rejected_total="); io::raw_u64(topo.rejected_ipis);
    io::raw_str("\n");

    // Honest boundary: PVH hands only the BSP to long mode.
    io::raw_str("[smp] note: APs modelled (INIT/SIPI/RUNNING logic);\n");
    io::raw_str("[smp]       real AP trampoline + per-CPU GDT/TSS is next step;\n");
    io::raw_str("[smp]       no ring-3 code is claimed running on an AP yet.\n");

    assert!(topo.bringup_complete());
    assert_eq!(topo.illegal_transitions, 0);
    assert_eq!(topo.cpus[0].state, CpuState::Bsp);
}

pub fn run() -> ! {
    io::raw_str("[hybrid] Malus hybrid-kernel experiment: start\n");
    print_manifest();
    print_topology();
    io::raw_str("[hybrid] done — fused manifest + SMP topology verified\n");
    crate::halt()
}
