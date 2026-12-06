// SPDX-License-Identifier: GPL-3.0-only
//! Host-side integration test for the kernel core.
//!
//! The same modules compiled into the boot image are pulled in here with
//! `#[path]`, so the scheduler, gate, domain tree and power plane are
//! exercised on the host in addition to the on-target self-check.  This is
//! where regressions in the *interaction* between subsystems get caught —
//! most importantly, that no caller can talk its way past a domain ceiling.
//!
//! Run: `rustc --test --edition 2021 tests/kernel_core.rs -o /tmp/malus-core && /tmp/malus-core`

#[path = "../src/contract/mod.rs"]
mod contract;
#[path = "../src/identity.rs"]
mod identity;
#[path = "../src/compat.rs"]
mod compat;
#[path = "../src/gate.rs"]
mod gate;
#[path = "../src/actor.rs"]
mod actor;
#[path = "../src/arbiter.rs"]
mod arbiter;
#[path = "../src/domain.rs"]
mod domain;
#[path = "../src/registry.rs"]
mod registry;
#[path = "../src/kpi_core.rs"]
mod kpi_core;
#[path = "../src/paging_core.rs"]
mod paging_core;
#[path = "../src/tss_core.rs"]
mod tss_core;
#[path = "../src/vfs_core.rs"]
mod vfs_core;
#[path = "../src/block.rs"]
mod block;
#[path = "../src/elf_core.rs"]
mod elf_core;
#[path = "../src/syscalls.rs"]
mod syscalls;
#[path = "../src/heap_core.rs"]
mod heap_core;
#[path = "../src/pmm_core.rs"]
mod pmm_core;
#[path = "../src/persist_core.rs"]
mod persist_core;
#[path = "../src/process_core.rs"]
mod process_core;
#[path = "../src/vmm_core.rs"]
mod vmm_core;
#[path = "../src/storage_bridge.rs"]
mod storage_bridge;

use arbiter::Arbiter;
use contract::{Class, Device, PowerState, Vow};
use domain::{Bound, Domain, DomainTree};
use gate::{Invoke, Op, Status};
use registry::{Plane, Registry};

fn fixture() -> (Arbiter, DomainTree, Registry) {
    let mut arbiter = Arbiter::new();
    let mut domains = DomainTree::new();
    let mut registry = Registry::new();

    domains.insert(Domain::new(0, "machine", None,
        Bound::new(1000, 8192, Class::Interactive, 0b111)));
    domains.insert(Domain::new(1, "interactive", Some(0),
        Bound::new(600, 4096, Class::Interactive, 0b011)));
    domains.insert(Domain::new(2, "batch", Some(0),
        Bound::new(200, 1024, Class::Utility, 0b100)));

    let shell = actor::Actor::new(1, "shell", Class::Interactive, 1);
    let child = shell.spawn(2, "child").unwrap();
    arbiter.admit(shell);
    arbiter.admit(child);
    arbiter.admit(actor::Actor::new(3, "indexer", Class::Background, 2));

    registry.attach(Device::new(10, Class::Standard), None, Plane::Power);
    registry.attach(Device::new(11, Class::Interactive), Some(10), Plane::Power);
    (arbiter, domains, registry)
}

#[test]
fn child_domain_bound_is_pointwise_narrowed() {
    let (_, domains, _) = fixture();
    let batch = domains.get(2).unwrap();
    // Requested ceiling was Utility, parent's was Interactive -> Utility.
    assert_eq!(batch.bound.ceiling, Class::Utility);
    assert_eq!(batch.bound.compute, 200);
    assert_eq!(batch.bound.pages, 1024);
    // Device mask is an AND, so the child cannot reach devices the root hid.
    assert_eq!(batch.bound.devices, 0b100);
    assert!(domains.allows(2, Class::Utility));
    assert!(!domains.allows(2, Class::Interactive));
}

#[test]
fn spawn_derives_a_weaker_handle() {
    let (arbiter, _, _) = fixture();
    let parent = arbiter.get(1).unwrap();
    let child = arbiter.get(2).unwrap();
    assert!(parent.root.grant.raw() > child.root.grant.raw());
    assert_eq!(child.parent, Some(1));
    assert_eq!(child.class, parent.class, "class is inherited");
    assert_eq!(child.vow, parent.vow, "vow is inherited");
}

#[test]
fn ceiling_cannot_be_bypassed_by_naming_another_domain() {
    let (mut arbiter, domains, mut registry) = fixture();
    // indexer is in "batch" (Utility ceiling).  Naming domain 1 in the call
    // must still be refused: the ceiling comes from the actor, not the args.
    let reply = gate::dispatch(
        Invoke::new(Op::DeclareClass, 3, Class::Interactive.raw() as u64, 1),
        &mut arbiter, &domains, &mut registry,
    );
    assert_eq!(reply.status, Status::Denied);
    assert_eq!(arbiter.get(3).unwrap().class, Class::Background);

    // A legal narrowing still succeeds.
    let ok = gate::dispatch(
        Invoke::new(Op::DeclareClass, 1, Class::Utility.raw() as u64, 0),
        &mut arbiter, &domains, &mut registry,
    );
    assert_eq!(ok.status, Status::Ok);
    assert_eq!(arbiter.get(1).unwrap().class, Class::Utility);
}

#[test]
fn escalation_is_refused_and_counted() {
    let (mut arbiter, _, _) = fixture();
    // indexer (Background) cannot escalate to Interactive even in isolation.
    assert!(!arbiter.declare_class(3, Class::Interactive));
    assert_eq!(arbiter.refused, 1);
    assert_eq!(arbiter.get(3).unwrap().class, Class::Background);
}

#[test]
fn scheduler_favours_interactive_by_weight() {
    let (mut arbiter, _, _) = fixture();
    let mut seq = [0u32; 24];
    let n = arbiter.run_slices(24, &mut seq);
    assert_eq!(n, 24);
    let interactive = seq[..n].iter()
        .filter(|id| arbiter.get(**id).map(|a| a.class == Class::Interactive).unwrap_or(false))
        .count();
    let background = seq[..n].iter()
        .filter(|id| arbiter.get(**id).map(|a| a.class == Class::Background).unwrap_or(false))
        .count();
    // Weight 256 vs 16 -> the interactive child must dominate the run queue.
    assert!(interactive > background * 3,
        "interactive={} background={} (weight ratio should show up)", interactive, background);
    assert!(arbiter.switches > 0);
    // vruntime accounting is monotone: nobody runs backwards.
    for a in arbiter.snapshot().iter().flatten() {
        assert!(a.vruntime > 0);
    }
}

#[test]
fn power_plane_wakes_root_first_and_orders_rungs() {
    let (_, _, mut registry) = fixture();
    assert!(registry.wake(11));
    let bus = registry.get(10).unwrap().device;
    let nic = registry.get(11).unwrap().device;
    assert_eq!(bus.state, PowerState::Awake);
    assert_eq!(nic.state, PowerState::Awake);
    // Off -> Cold -> Doze -> Idle -> Awake = 4 rungs each, root and leaf.
    assert_eq!(bus.transitions, 4);
    assert_eq!(nic.transitions, 4);
    assert_eq!(registry.transitions, 8);
    assert!(registry.sleep(11));
    assert_eq!(registry.get(11).unwrap().device.state, PowerState::Cold);
    assert_eq!(registry.count_in_plane(Plane::Power, PowerState::Awake), 0);
}

#[test]
fn gate_identity_and_vow_are_consistent() {
    let (mut arbiter, domains, mut registry) = fixture();
    let id = gate::dispatch(Invoke::new(Op::Identity, 0, 0, 0),
        &mut arbiter, &domains, &mut registry);
    assert_eq!(id.value, identity::VERSION_CODE);

    let v = gate::dispatch(Invoke::new(Op::NarrowVow, 1, Vow::STDIO, 0),
        &mut arbiter, &domains, &mut registry);
    assert_eq!(v.status, Status::Ok);
    let a = arbiter.get(1).unwrap();
    assert!(!a.vow.permits(Vow::NET));
    assert!(a.vow.permits(Vow::STDIO));
    // Regaining a promise must fail.
    let again = gate::dispatch(Invoke::new(Op::NarrowVow, 1, Vow::NET, 0),
        &mut arbiter, &domains, &mut registry);
    assert_eq!(again.status, Status::Denied);
}

#[test]
fn irq_table_is_independent_of_domain_ceiling() {
    // An external device source claiming an interrupt must not be able to
    // influence the authority model: the two state machines are separate,
    // and neither is reachable through the other.
    let (mut arbiter, domains, mut registry) = fixture();
    let mut table = kpi_core::IrqTable::new();
    assert_eq!(table.register(kpi_core::IRQ_BASE + 5, "peripheral"), 0);
    assert!(table.note_delivery(kpi_core::IRQ_BASE + 5));
    assert_eq!(table.deliveries_for(kpi_core::IRQ_BASE + 5), 1);

    let escalation = gate::dispatch(
        Invoke::new(Op::DeclareClass, 3, Class::Interactive.raw() as u64, 1),
        &mut arbiter, &domains, &mut registry);
    assert_eq!(escalation.status, Status::Denied);
    assert_eq!(table.active_count(), 1, "gate activity must not disturb IRQs");
}

#[test]
fn irq_history_survives_release() {
    let mut table = kpi_core::IrqTable::new();
    let v = kpi_core::IRQ_BASE + 7;
    assert_eq!(table.register(v, "device"), 0);
    assert!(table.note_delivery(v));
    assert_eq!(table.release(v), 0);
    assert_eq!(table.active_count(), 0);
    assert_eq!(table.deliveries_for(v), 1, "teardown must not erase diagnostics");
}

#[test]
fn allocation_flags_reject_unknown_guarantees() {
    assert!(kpi_core::gfp_valid(kpi_core::GFP_KERNEL));
    assert!(kpi_core::gfp_valid(kpi_core::GFP_ATOMIC | kpi_core::GFP_DMA));
    assert!(!kpi_core::gfp_valid(1 << 20));
}

#[test]
fn ring3_frame_carries_dpl3_selectors() {
    use paging_core::UserFrame;
    // GDT: user code index 3 (0x18), user data index 4 (0x20).
    let f = UserFrame::new(0x4000_0000, 0x18, 0x4000_2ff8, 0x20);
    assert_eq!(f.cs, 0x1b, "code selector must be DPL 3");
    assert_eq!(f.ss, 0x23, "data selector must be DPL 3");
    assert_eq!(f.rflags & 0x200, 0x200, "IF must be set for user execution");
    assert_eq!(f.rip, 0x4000_0000);
    // Kernel selectors with RPL 3 are rejected by iretq; we never form them.
    assert_ne!(f.cs & !3, 0x08);
}

#[test]
fn user_and_kernel_pages_are_not_interchangeable() {
    use paging_core::*;
    let mut p4 = [0u64; ENTRIES];
    let mut p3 = [0u64; ENTRIES];
    let mut p2 = [0u64; ENTRIES];
    let mut p1 = [0u64; ENTRIES];
    // Kernel low-half huge page: supervisor only.
    map_1gib(&mut p4, &mut p3, 0, 0, 0, 0, false);
    // A user page in PDPT[1].
    map_4kib(&mut p4, &mut p3, &mut p2, &mut p1,
        0, 0, 0, 0x5000, 0x4000_0000, true);
    assert!(!permits(&p4, &p3, &p2, &p1, 0x20_0000, true),
        "ring 3 must not read kernel code");
    assert!(permits(&p4, &p3, &p2, &p1, 0x4000_0000, true),
        "ring 3 must read its own page");
}

#[test]
fn host_repro_selfcheck() {
    use storage_bridge::Bridge;
    let mut br = Bridge::new(4);
    let mut bd = block::Device::new(4);
    let mut bq = block::Queue::new();
    let _ = br.write(&mut bd, 1, b"tier2");
    let _ = br.write(&mut bd, 3, b"disk");
    let staged = br.stage_dirty(&mut bq).unwrap_or(0);
    let zero = [0u8; block::SECTOR];
    let flushed = br.commit_dirty(&mut bd, &mut bq, &zero).unwrap_or(0);
    assert_eq!(staged, 2);
    assert_eq!(flushed, 2);
}

#[path = "../src/elf_loader.rs"]
mod elf_loader;
