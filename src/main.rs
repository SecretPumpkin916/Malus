// SPDX-License-Identifier: GPL-3.0-only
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
mod apic;
mod arbiter;
mod boot;
#[cfg(feature = "hybrid_demo")]
mod fusion_core;
#[cfg(feature = "hybrid_demo")]
mod smp_core;
#[cfg(feature = "hybrid_demo")]
mod hybrid;
mod block;
mod compat;
mod contract;
mod domain;
mod gate;
mod gdt_core;
mod heap;
mod heap_core;
mod pmm_core;
mod persist_core;
mod process_core;
mod fork_core;
mod sched_core;
#[cfg(feature = "pi_demo")]
mod pi_core;
#[cfg(feature = "pi_demo")]
mod pi;
#[cfg(feature = "pic_demo")]
mod pic_core;
#[cfg(feature = "pic_demo")]
mod pic_demo;
#[cfg(feature = "preempt_demo")]
mod preempt;
#[cfg(feature = "lifecycle_demo")]
mod lifecycle_core;
#[cfg(feature = "lifecycle_demo")]
mod lifecycle;
#[cfg(feature = "wait_demo")]
mod wait_core;
#[cfg(feature = "wait_demo")]
mod blocking_wait;
#[cfg(feature = "nice_demo")]
mod nice;
mod vmm_core;
mod storage_bridge;
mod elf_loader;
mod vbe;
mod pf_core;
mod elf_map;
#[cfg(any(feature = "elf_exec_demo", feature = "c_demo"))]
mod elf_exec;
#[cfg(feature = "elf_exec_demo")]
mod elf_exec_demo;
#[cfg(feature = "c_demo")]
mod c_demo;
// Always compiled so the pf_entry assembly stub's `pf_unhandled` symbol is
// defined even when the default build routes #PF to the generic fault gate.
mod pf;
#[cfg(feature = "vbe_desktop")]
mod desktop;
// Host-testable cores: always declared so `rustc --test` can build them
// standalone; the kernel-side glue below is desktop-only.
mod clock_core;
mod input_core;
#[cfg(feature = "vbe_desktop")]
mod clock;
#[cfg(feature = "virtio_probe")]
mod pci;
#[cfg(feature = "virtio_probe")]
mod virtqueue;
#[cfg(feature = "virtio_probe")]
mod virtio_blk;
#[cfg(feature = "virtio_probe")]
mod virtio_probe;
mod identity;
mod idt;
mod int_asm;
mod io;
mod pic;
mod pit;
mod driver_sample;
mod kpi;
mod kpi_core;
mod registry;
mod runtime;
mod paging;
mod paging_core;
mod spaces;
mod user;
mod user_asm;
mod tss;
mod tss_core;
mod vfs_core;
mod storage;
mod elf_core;
mod syscalls;
mod trace;

use core::panic::PanicInfo;
extern "C" { fn actor_thunk(); }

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
    let arbiter = self_check();
    #[cfg(feature = "c_demo")]
    {
        let _ = arbiter;
        c_demo::run()
    }
    #[cfg(all(not(feature = "c_demo"), feature = "hybrid_demo"))]
    {
        let _ = arbiter;
        hybrid::run()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), feature = "pi_demo"))]
    {
        let _ = arbiter;
        pi::run()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), feature = "pic_demo"))]
    {
        let _ = arbiter;
        pic_demo::run()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), feature = "nice_demo"))]
    {
        let _ = arbiter;
        nice::run()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), not(feature = "nice_demo"), feature = "wait_demo"))]
    {
        let _ = arbiter;
        blocking_wait::run()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), not(feature = "wait_demo"), feature = "lifecycle_demo"))]
    {
        let _ = arbiter;
        lifecycle::run()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), not(feature = "nice_demo"), not(feature = "wait_demo"), not(feature = "lifecycle_demo"), feature = "preempt_demo"))]
    {
        let _ = arbiter;
        preempt::run()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), not(feature = "nice_demo"), not(feature = "wait_demo"), not(feature = "lifecycle_demo"), not(feature = "preempt_demo"), feature = "elf_exec_demo"))]
    {
        let _ = arbiter;
        elf_exec_demo::run()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), not(feature = "nice_demo"), not(feature = "wait_demo"), not(feature = "lifecycle_demo"), not(feature = "preempt_demo"), not(feature = "elf_exec_demo"), feature = "pf_demo"))]
    {
        let _ = arbiter;
        pf::demo()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), not(feature = "nice_demo"), not(feature = "wait_demo"), not(feature = "lifecycle_demo"), not(feature = "preempt_demo"), not(feature = "elf_exec_demo"), not(feature = "pf_demo"), feature = "virtio_probe"))]
    {
        let _ = arbiter;
        let ok = virtio_probe::run();
        println!("[virtio] probe result: {}", ok);
        halt()
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), not(feature = "nice_demo"), not(feature = "wait_demo"), not(feature = "lifecycle_demo"), not(feature = "preempt_demo"), not(feature = "elf_exec_demo"), not(feature = "pf_demo"),
            not(feature = "virtio_probe"), feature = "vbe_desktop"))]
    {
        let _ = arbiter;
        desktop::run();
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), not(feature = "nice_demo"), not(feature = "wait_demo"), not(feature = "lifecycle_demo"), not(feature = "preempt_demo"), not(feature = "elf_exec_demo"), not(feature = "pf_demo"),
                not(feature = "virtio_probe"), not(feature = "vbe_desktop"),
                feature = "user_demo"))]
    {
        let _ = arbiter;
        user::demo();
    }
    #[cfg(all(not(feature = "c_demo"), not(feature = "hybrid_demo"), not(feature = "pi_demo"), not(feature = "pic_demo"), not(feature = "nice_demo"), not(feature = "wait_demo"), not(feature = "lifecycle_demo"), not(feature = "preempt_demo"), not(feature = "elf_exec_demo"), not(feature = "pf_demo"),
                not(feature = "virtio_probe"), not(feature = "vbe_desktop"),
                not(feature = "user_demo")))]
    start_preemption(arbiter)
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
fn self_check() -> Arbiter {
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

    // ---- compatibility layer: two foreign ABIs, one gate ----
    let foreign = gate::dispatch(
        Invoke::new(Op::ViaAbi, compat::Abi::SysV as u8 as u64, 157, 1),
        &mut arbiter, &domains, &mut registry,
    );
    let mach = gate::dispatch(
        Invoke::new(Op::ViaAbi, compat::Abi::Mach as u8 as u64, 0x1000_0001, 1),
        &mut arbiter, &domains, &mut registry,
    );
    let rejected = gate::dispatch(
        Invoke::new(Op::ViaAbi, compat::Abi::SysV as u8 as u64, 9999, 0),
        &mut arbiter, &domains, &mut registry,
    );
    println!("[abi]   sysv(prctl)={:?} mach(readclass)={:?} unknown={:?}",
        foreign.status, mach.status, rejected.status);
    trace.push(Origin::Gate, 0x31, foreign.value, Class::Standard);

    // ---- externally-authored driver over the internal API surface ----
    // Firmware-equivalent setup: put the expected ID in the MMIO register
    // block, exactly as device discovery would before a driver probes it.
    let mmio = driver_sample::MMIO_BASE as usize;
    kpi::writel(mmio + 0x00, 0x4D41_4C55);
    kpi::writel(mmio + 0x08, 0);

    let mut card = driver_sample::Device::probe();
    println!("[kpi]   probe={} irq_claim={} map={:#x}",
        card.is_some(), kpi::irq_active_count(),
        kpi::ioremap(driver_sample::MMIO_BASE, driver_sample::MMIO_SIZE).unwrap_or(0));
    if let Some(ref mut dev) = card {
        let delivered = dev.poke();
        println!("[kpi]   poke={} driver_handler_calls={} irq_deliveries={} status={:#x}",
            delivered, driver_sample::handler_calls(),
            kpi::irq_deliveries(driver_sample::IRQ_VECTOR), dev.status());
        let (reg, rel, rej, _tot) = kpi::irq_stats();
        println!("[kpi]   register={} release={} reject={} alloc_fail={}",
            reg, rel, rej, kpi::allocation_failures());
    }
    if let Some(dev) = card {
        dev.teardown();
    }
    println!("[kpi]   irq_active_after_teardown={}", kpi::irq_active_count());
    trace.push(Origin::Gate, 0x32, kpi::irq_deliveries(driver_sample::IRQ_VECTOR) as u64, Class::Standard);

    // ---- storage stack: namespace -> checksummed block device ----
    let store = unsafe { &mut *core::ptr::addr_of_mut!(storage::STORE) };
    let cfg = store.create(vfs_core::ROOT, b"config", vfs_core::READ | vfs_core::WRITE, vfs_core::ALL).unwrap();
    let wrote = store.write(cfg, b"mode=interactive", vfs_core::ALL);
    let mut buf = [0u8; 32];
    let got = store.read(cfg, &mut buf, vfs_core::ALL).unwrap_or(0);
    let denied = store.write(cfg, b"x", vfs_core::READ).is_err();
    let resolved = store.vfs.resolve(b"/config", vfs_core::ALL).unwrap();
    println!("[vfs]   create={} write={:?} read={} bytes='{}' denied_write={} resolve={} blocks={}",
        cfg, wrote, got, core::str::from_utf8(&buf[..got]).unwrap_or("?"),
        denied, resolved, store.submitted());
    // Media corruption must be detected, never served upward — then repair
    // the sector so a later user process can read the file normally.
    store.disk.corrupt(cfg as usize + 1, 0);
    let corrupt_read = store.read(cfg, &mut buf, vfs_core::ALL).is_err();
    println!("[vfs]   corruption detected={} count={}", corrupt_read, store.corruptions());
    let _ = store.write(cfg, b"mode=interactive", vfs_core::ALL); // scrub/repair
    #[cfg(feature = "shell_demo")]
    {
        // The shell's demo filesystem: a readable greeting and version file.
        let readme = store.create(vfs_core::ROOT, b"README",
            vfs_core::READ | vfs_core::WRITE, vfs_core::ALL).unwrap();
        let _ = store.write(readme, b"Malus 0.1.0 - standalone Rust kernel", vfs_core::ALL);
        let ver = store.create(vfs_core::ROOT, b"version",
            vfs_core::READ | vfs_core::WRITE, vfs_core::ALL).unwrap();
        let _ = store.write(ver, b"0.1.0-fuji", vfs_core::ALL);
        // A real subdirectory so `cd` has somewhere to go and `cat motd`
        // proves relative paths resolve against the new cwd.  Files are
        // created via the VFS directly (Storage::create is file-only).
        let etc = store.vfs.create(vfs_core::ROOT, b"etc",
            vfs_core::Kind::Dir, vfs_core::ALL, vfs_core::ALL).unwrap();
        let motd = store.vfs.create(etc, b"motd",
            vfs_core::Kind::File, vfs_core::READ | vfs_core::WRITE, vfs_core::ALL).unwrap();
        let _ = store.write(motd, b"cd works: relative paths resolve", vfs_core::ALL);
        println!("[vfs]   shell filesystem: /config /README /version /etc/motd");
    }
    trace.push(Origin::Port, 0x41, got as u64, Class::Standard);

    // ---- tier-2 foundations: recyclable heap, page frames, snapshots ----
    {
        use pmm_core::Pmm;
        let mut map = [0u64; 4];
        let mut pm = Pmm::new(256);
        if pm.init(&mut map).is_ok() {
            let f = pm.alloc(&mut map, 0).unwrap_or(0);
            let _ = pm.free(&mut map, f);
        }
        // Snapshot round-trip of the first sector of /config's backing store.
        let mut image = [0u8; persist_core::HEADER + persist_core::SECTOR + 4];
        let mut one = [[0u8; persist_core::SECTOR]; 1];
        let mut out = [0u8; 32];
        let n = store.read(cfg, &mut out, vfs_core::ALL).unwrap_or(0);
        one[0][..n].copy_from_slice(&out[..n]);
        if let Ok(len) = persist_core::encode(&one, &mut image) {
            let mut back = [[0u8; persist_core::SECTOR]; 1];
            if persist_core::decode(&image[..len], &mut back).is_ok() {
                let mut pt = process_core::ProcessTable::new();
        let root = pt.spawn(0, 0x4000_0000).unwrap_or(0);
        let child = pt.fork(root, 0x4000_1000).unwrap_or(0);
        let _ = pt.exit(child, 0);
        let _ = pt.wait(root);
        let mut vm = vmm_core::Vmm::new();
        let _ = vm.map(1, 42);
        let _ = vm.handle_fault(2, 43);
        // Device is ~32 KiB (64 sectors x 512B) — too large for the boot
        // stack.  Kernel self-check covers the lightweight state machine
        // (dirty bitmap + staging); host tests cover device I/O + snapshots.
        use storage_bridge::Bridge;
        let mut br = Bridge::new(4);
        let mut bq = block::Queue::new();
        let _ = br.mark_dirty(1);
        let _ = br.mark_dirty(3);
        let staged = br.stage_dirty(&mut bq).unwrap_or(0);
        let dirty = br.dirty_count();
        let pending = bq.pending();
        let _ = bq.next();
        println!("[tier2] heap_frees={} pmm_free={} snapshot={} bytes procs={} forks={} pf={} staged={} dirty={} pending={}",
                    heap::frees(), pm.free_count(), len, pt.live, pt.forks, vm.faults, staged, dirty, pending);
            }
        }
    }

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
    assert_eq!(driver_sample::handler_calls(), 1, "external driver handler must run once");
    assert_eq!(kpi::irq_active_count(), 0, "teardown must release every IRQ");
    assert_eq!(kpi::irq_deliveries(driver_sample::IRQ_VECTOR), 1);
    assert_eq!(store.vfs.denials(), 1, "the unauthorised write must be refused exactly once");
    assert_eq!(store.corruptions(), 1, "media corruption must be detected once");
    assert_eq!(gate::dispatch(Invoke::new(Op::Identity, 0, 0, 0), &mut arbiter, &domains, &mut registry).value,
        identity::VERSION_CODE);
    println!("[check]  all contract assertions passed (incl. ceiling bypass)");
    arbiter
}

/// Hand the CPU to the preemptive runtime.  Everything before this point is
/// single-threaded setup; after it, the arbiter owns the machine.
fn start_preemption(arbiter: Arbiter) -> ! {
    println!();
    println!("[sched]  installing IDT + periodic timer...");
    unsafe {
        idt::init();
        pic::init();
        pit::start();
        println!("[sched]  pit channel0 armed, irq0 -> vector {:#04x}", idt::TIMER_VECTOR);
    }

    runtime::Runtime::install(arbiter);
    // Reset virtual runtimes: the self-check already charged twelve slices,
    // which would bias the real schedule before it begins.
    {
        let rt = runtime::Runtime::get();
        for slot in rt.arbiter.snapshot_mut().iter_mut().flatten() {
            slot.vruntime = 0;
            slot.state = actor::ActorState::Ready;
        }
    }

    for id in [1u32, 2, 3] {
        runtime::Runtime::prepare(id, actor_thunk as usize as u64);
    }
    runtime::Runtime::get().current = Some(1);

    println!("[sched]  preemptive loop started: vector={:#04x}", idt::TIMER_VECTOR);

    // No `sti` here on purpose.  `Runtime::enter` jumps through `iretq`,
    // which restores the synthetic RFLAGS (IF=1) atomically with the stack
    // switch.  Enabling interrupts one instruction earlier would let the
    // timer fire before the first context is live, corrupting that stack.
    runtime::Runtime::enter(1)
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
