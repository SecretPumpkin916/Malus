// SPDX-License-Identifier: MIT
//! Malus — kernel entry point.
//!
//! `rust_main` is called by the boot stub in `boot.rs` with the firmware
//! handoff value in `rdi` and the start-information pointer in `rsi`.
//! Everything after this point is ordinary Rust: no foreign runtime, no
//! borrowed kernel tree.

#![no_std]
#![no_main]
#![feature(alloc_error_handler)]

extern crate alloc;

mod actor;
mod arbiter;
mod boot;
mod contract;
mod domain;
mod gate;
mod heap;
mod identity;
mod io;
mod registry;
mod trace;

use core::panic::PanicInfo;

use arbiter::Arbiter;
use contract::{Class, Device, Event, Grant, Handle, Port, Posting, PowerState, Vow};
use domain::{Bound, Domain, DomainTree};
use gate::{Invoke, Op, Status};
use registry::{Plane, Registry};
use trace::{Origin, Trace};

#[unsafe(no_mangle)]
pub extern "C" fn rust_main(magic: u64, info_ptr: u64) -> ! {
    io::console_init();
    banner(magic, info_ptr);
    self_check();
    println!();
    println!("[idle]  kernel parked. hlt.");
    halt()
}

fn banner(magic: u64, info_ptr: u64) {
    println!("+--------------------------------------------------+");
    println!("|  {} ", identity::banner_line());
    println!("|  {} ", identity::MOTTO);
    println!("+--------------------------------------------------+");
    println!("[boot]  handoff arg0 = {:#010x}", magic);
    println!("[boot]  start info   = {:#010x}", info_ptr);
    println!("[boot]  heap arena = {} KiB", heap::HEAP_SIZE / 1024);
    println!();
}

/// A real boot self-check.  Nothing here is a stub: the arbiter schedules,
/// the gate validates, the registry walks its power plane and the trace ring
/// records every step.  The serial line is the observability surface.
fn self_check() {
    let mut arbiter = Arbiter::new();
    let mut domains = DomainTree::new();
    let mut registry = Registry::new();
    let mut port: Port<8> = Port::new();
    let mut trace = Trace::new();

    // ---- resource tree: a parent bound narrows every child ----
    let root = Domain::new(
        0,
        "machine",
        None,
        Bound::new(1000, 8192, Class::Interactive, 0b111),
    );
    let ui = Domain::new(
        1,
        "interactive",
        Some(0),
        Bound::new(600, 4096, Class::Interactive, 0b011),
    );
    let batch = Domain::new(
        2,
        "batch",
        Some(0),
        Bound::new(200, 1024, Class::Utility, 0b100),
    );
    let inserted = domains.insert(root) as u8 + domains.insert(ui) as u8 + domains.insert(batch) as u8;
    trace.push(Origin::Domain, 0x10, inserted as u64, Class::Standard);
    println!("[domain] {} domains; batch ceiling = {}", domains.len(),
        domains.get(2).map(|d| d.bound.ceiling.name()).unwrap_or("?"));

    // ---- actors: spawn derives a weaker handle, never invents one ----
    let shell = actor::Actor::new(1, "shell", Class::Interactive, 1);
    let child = shell.spawn(2, "child").unwrap();
    let indexer = actor::Actor::new(3, "indexer", Class::Background, 2);
    let accepted = arbiter.admit(shell) as u8
        + arbiter.admit(child) as u8
        + arbiter.admit(indexer) as u8;
    trace.push(Origin::Arbiter, 0x20, accepted as u64, Class::Standard);
    println!("[actor]  {} admitted; child root grant = {:#04x}",
        arbiter.len(), arbiter.get(2).unwrap().root.grant.raw());

    // ---- the gate: the domain ceiling is taken from the actor, not the call ----
    let escalate = gate::dispatch(
        Invoke::new(Op::DeclareClass, 3, Class::Interactive.raw() as u64, 1),
        &mut arbiter, &domains, &mut registry,
    );
    // indexer lives in "batch" (Utility ceiling).  Even though the call
    // names domain 1, the ceiling still comes from the actor's own domain.
    println!("[gate]   declare(indexer, interactive) -> {:?} (ceiling)", escalate.status);
    let narrow = gate::dispatch(
        Invoke::new(Op::DeclareClass, 1, Class::Utility.raw() as u64, 0),
        &mut arbiter, &domains, &mut registry,
    );
    trace.push(Origin::Gate, 0x30, narrow.value, Class::Utility);
    println!("[gate]   declare(shell, utility) -> {:?} (narrowing allowed)", narrow.status);

    // ---- vow + handle: monotone, no amplification ----
    let vow = gate::dispatch(
        Invoke::new(Op::NarrowVow, 1, Vow::STDIO | Vow::RPATH, 0),
        &mut arbiter, &domains, &mut registry,
    );
    let attenuate = gate::dispatch(
        Invoke::new(Op::Attenuate, 1, Grant::POWER | Grant::SPAWN, 0),
        &mut arbiter, &domains, &mut registry,
    );
    println!("[gate]   narrow_vow -> {:?}, attenuate -> {:?}", vow.status, attenuate.status);
    let shell = arbiter.get(1).unwrap();
    println!("[actor]  shell vow={:#x} grant={:#04x} net_permitted={}",
        shell.vow.raw(), shell.root.grant.raw(), shell.vow.permits(Vow::NET));

    // ---- the arbiter actually schedules: interactive wins more slices ----
    let mut seq = [0u32; 12];
    let n = arbiter.run_slices(12, &mut seq);
    trace.push(Origin::Arbiter, 0x21, arbiter.ticks, Class::Standard);
    print!("[sched]  ");
    for id in &seq[..n] {
        print!("{} ", id);
    }
    println!();
    let mut interactive_slices = 0usize;
    for id in &seq[..n] {
        if let Some(a) = arbiter.get(*id) {
            if a.class == Class::Interactive { interactive_slices += 1; }
        }
    }
    println!("[sched]  ticks={} switches={} interactive_slices={}/{} refused={}",
        arbiter.ticks, arbiter.switches, interactive_slices, n, arbiter.refused);

    // ---- one wait point: five sources, ordered by class ----
    port.post(Posting::new(Event::Timer, 3, Class::Background, 0));
    port.post(Posting::new(Event::Io, 1, Class::Interactive, 0xC0DE));
    port.post(Posting::new(Event::Device, 4, Class::Utility, 0));
    let first = port.take().unwrap();
    trace.push(Origin::Port, 0x40, first.payload, first.class);
    println!("[port]   {} pending; first = {} from class {}",
        port.len() + 1, first.event.name(), first.class.name());

    // ---- the power plane: root wakes before leaf, one rung at a time ----
    let bus = Device::new(10, Class::Standard);
    let nic = Device::new(11, Class::Interactive);
    let disk = Device::new(12, Class::Utility);
    registry.attach(bus, None, Plane::Power);
    registry.attach(nic, Some(10), Plane::Power);
    registry.attach(disk, Some(10), Plane::Functional);
    let woke = registry.wake(11);
    trace.push(Origin::Power, 0x50, registry.transitions as u64, Class::Interactive);
    println!("[power]  wake(nic) = {}; transitions = {}; bus = {}, nic = {}",
        woke, registry.transitions,
        registry.get(10).unwrap().device.state.name(),
        registry.get(11).unwrap().device.state.name());
    let slept = registry.sleep(11);
    println!("[power]  sleep(nic) = {}; transitions = {}; awake_in_power_plane = {}",
        slept, registry.transitions, registry.count_in_plane(Plane::Power, PowerState::Awake));

    // ---- unified trace ----
    println!("[trace]  {} records ({} total):", trace.len(), trace.total);
    for i in 0..trace.len() {
        if let Some(r) = trace.at(i) {
            println!("         #{:02} {:<8} code={:#04x} arg={:#x} class={}",
                r.seq, r.origin.name(), r.code, r.arg, r.class.name());
        }
    }

    // ---- contract assertions at boot: panic here means a broken kernel ----
    assert_eq!(Grant::from_raw(Grant::READ).derive(Grant::WRITE), None);
    assert_eq!(Vow::UNSET.narrow(Vow::from_raw(Vow::STDIO)).is_some(), true);
    assert!(PowerState::Off.skips_rungs(PowerState::Doze));
    assert_eq!(Handle::new(1, Grant::ALL).transfer(2, Grant::READ).is_some(), true);
    assert_eq!(domains.allows(2, Class::Interactive), false);
    // Regression: a caller cannot name a permissive domain to escape its
    // ceiling.  indexer is in "batch"; naming domain 1 must still be denied.
    let bypass = gate::dispatch(
        Invoke::new(Op::DeclareClass, 3, Class::Interactive.raw() as u64, 1),
        &mut arbiter, &domains, &mut registry,
    );
    assert_eq!(bypass.status, Status::Denied, "domain ceiling must not be caller-controlled");
    assert_eq!(gate::dispatch(Invoke::new(Op::Identity, 0, 0, 0), &mut arbiter, &domains, &mut registry).value,
        identity::VERSION_CODE);
    println!("[check]  all contract assertions passed (incl. ceiling bypass)");
}

#[inline(always)]
pub fn halt() -> ! {
    loop {
        // SAFETY: `hlt` only parks the CPU until the next interrupt.
        unsafe { core::arch::asm!("hlt", options(nomem, nostack)) };
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!();
    println!("[panic] {}", info);
    halt()
}

#[alloc_error_handler]
fn alloc_error(_: core::alloc::Layout) -> ! {
    println!("[alloc] arena exhausted");
    halt()
}
