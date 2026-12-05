// SPDX-License-Identifier: GPL-3.0-only
//! malusctl — inspect the kernel's contracts from the host.
//!
//! This tool compiles against the *same* contract source as the kernel, so
//! the numbers it prints cannot drift from the numbers the arbiter uses.
//! Run: `rustc --edition 2021 tools/malusctl.rs -o /tmp/malusctl && /tmp/malusctl`

#[path = "../src/contract/mod.rs"]
mod contract;
#[path = "../src/identity.rs"]
mod identity;

use contract::{Class, ClassMap, Grant, PowerState, Vow};

fn main() {
    println!("{}", identity::banner_line());
    println!("{}\n", identity::MOTTO);

    println!("CLASS MAP — one declaration, every layer derived from it");
    println!("{:<14} {:>7} {:>6} {:>6} {:>6} {:>9} {:>8}",
        "class", "weight", "bias", "lane", "wire", "irq_bias", "reclaim");
    for class in Class::ALL {
        let m = ClassMap::of(class);
        println!("{:<14} {:>7} {:>6} {:>6} {:>6} {:>9} {:>8}",
            m.class.name(), m.weight, m.bias, m.lane, m.wire, m.irq_bias,
            if m.reclaim_first { "first" } else { "later" });
    }

    println!("\nPOWER PLANE — legal rungs, no skips");
    let states = [PowerState::Off, PowerState::Cold, PowerState::Doze,
                  PowerState::Idle, PowerState::Awake];
    for s in states {
        let up = s.up().map(|x| x.name()).unwrap_or("-");
        let down = s.down().map(|x| x.name()).unwrap_or("-");
        println!("  {:<6} up={:<6} down={:<6} skips_to_doze={}",
            s.name(), up, down, s.skips_rungs(PowerState::Doze));
    }

    println!("\nRIGHTS — no amplification");
    let holder = Grant::from_raw(Grant::READ | Grant::CONTROL);
    println!("  holder = {:#04x}", holder.raw());
    println!("  derive(READ)   = {:?}", holder.derive(Grant::READ).map(|g| g.raw()));
    println!("  derive(WRITE)  = {:?} (must be None)", holder.derive(Grant::WRITE).map(|g| g.raw()));
    println!("  derive(POWER)  = {:?} (must be None)", holder.derive(Grant::POWER).map(|g| g.raw()));

    println!("\nVOW — monotone intent");
    println!("  UNSET permits NET     = {}", Vow::UNSET.permits(Vow::NET));
    let narrow = Vow::from_raw(Vow::STDIO | Vow::RPATH);
    println!("  narrow permits NET    = {}", narrow.permits(Vow::NET));
    println!("  narrow back to BROAD  = {:?} (must be None)", narrow.narrow(Vow::BROAD));

    println!("\nCULTIVARS — {}", identity::CULTIVARS.join(" -> "));
}
