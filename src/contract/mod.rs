// SPDX-License-Identifier: GPL-3.0-only
//! # Malus contracts
//!
//! Five types, five invariants.  They depend only on `core`, so the exact
//! same source is compiled into the kernel and into host-side unit tests.
//! The kernel adds side effects (actors, domains, devices, ports); this
//! module owns the semantics.  If a state is illegal it cannot be built —
//! that is the "microkernel discipline" expressed in a type, not a comment.

pub mod class;
pub mod event;
pub mod grant;
pub mod power;
pub mod vow;

pub use class::{Class, ClassMap};
pub use event::{Event, Port, Posting};
pub use grant::{Grant, Handle};
pub use power::{Device, PowerState};
pub use vow::Vow;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_map_is_total_and_monotonic() {
        let mut last_weight = 0u16;
        let mut last_lane = u8::MAX;
        for class in Class::ALL {
            let m = ClassMap::of(class);
            assert!(m.weight > last_weight, "weight must grow with class");
            assert!(m.lane < last_lane, "lane must improve with class");
            assert!(m.bias >= -20 && m.bias <= 19);
            // One class, one source of truth: wire and lane cannot disagree.
            assert_eq!(m.wire, m.lane);
            last_weight = m.weight;
            last_lane = m.lane;
        }
        assert!(ClassMap::of(Class::Background).reclaim_first);
        assert!(!ClassMap::of(Class::Interactive).reclaim_first);
    }

    #[test]
    fn class_rejects_bad_raw_and_blocks_escalation() {
        assert_eq!(Class::from_raw(3), Some(Class::Interactive));
        assert_eq!(Class::from_raw(4), None);
        assert!(Class::Interactive.may_narrow_to(Class::Background));
        assert!(!Class::Background.may_narrow_to(Class::Interactive));
        assert_eq!(Class::Utility.inherited(), Class::Utility);
    }

    #[test]
    fn grant_cannot_amplify() {
        let holder = Grant::from_raw(Grant::READ | Grant::CONTROL);
        assert!(holder.has(Grant::READ));
        assert!(!holder.has(Grant::WRITE));
        assert_eq!(holder.derive(Grant::READ), Some(Grant::from_raw(Grant::READ)));
        assert_eq!(holder.derive(Grant::WRITE), None);
        let weak = holder.attenuate(Grant::CONTROL);
        assert_eq!(weak.derive(Grant::CONTROL), None);
        assert!(weak.withdraw().is_empty());
        // Widening bits beyond the defined mask is discarded, never stored.
        assert_eq!(Grant::from_raw(u64::MAX), Grant::ALL);
    }

    #[test]
    fn handle_transfer_is_subset_only() {
        let h = Handle::new(7, Grant::from_raw(Grant::READ | Grant::MAP));
        assert!(h.allows(Grant::MAP));
        assert_eq!(
            h.transfer(9, Grant::READ),
            Some(Handle::new(9, Grant::from_raw(Grant::READ)))
        );
        assert_eq!(h.transfer(9, Grant::POWER), None);
        assert!(!h.closed().allows(Grant::READ));
    }

    #[test]
    fn vow_is_monotone_and_unset_means_full_reach() {
        assert!(Vow::UNSET.permits(Vow::NET));
        let broad = Vow::BROAD;
        let narrow = Vow::from_raw(Vow::STDIO | Vow::RPATH);
        assert_eq!(broad.narrow(narrow), Some(narrow));
        assert_eq!(narrow.narrow(broad), None, "promises cannot be regained");
        assert_eq!(Vow::UNSET.narrow(narrow), Some(narrow));
        assert!(!narrow.permits(Vow::NET));
        assert!(narrow.permits(Vow::STDIO));
    }

    #[test]
    fn power_never_skips_a_rung() {
        use PowerState::*;
        assert_eq!(Off.up(), Some(Cold));
        assert_eq!(Awake.up(), None);
        assert_eq!(Off.down(), None);
        assert_eq!(Cold.step_toward(Idle), Some(Doze));
        assert_eq!(Awake.step_toward(Awake), Some(Awake));
        assert!(Off.skips_rungs(Doze));
        assert!(!Idle.skips_rungs(Doze));
        assert_eq!(PowerState::from_raw(9), None);
    }

    #[test]
    fn device_resumes_and_suspends_rung_by_rung() {
        let mut d = Device::new(1, Class::Interactive);
        assert!(d.resume());
        assert_eq!(d.state, PowerState::Awake);
        // Off -> Cold -> Doze -> Idle -> Awake = 4 resume callbacks
        assert_eq!(d.transitions, 4);
        assert!(d.suspend());
        assert_eq!(d.state, PowerState::Cold);
        assert_eq!(d.transitions, 4 + 3);
        assert_eq!(d.with_class(Class::Background).class, Class::Background);
    }

    #[test]
    fn port_unifies_sources_and_orders_by_class() {
        let mut p: Port<4> = Port::new();
        p.post(Posting::new(Event::Timer, 1, Class::Background, 0));
        p.post(Posting::new(Event::Io, 2, Class::Interactive, 42));
        p.post(Posting::new(Event::Child, 3, Class::Utility, 0));
        assert_eq!(p.len(), 3);
        // The interactive completion wins despite arriving second.
        let first = p.take().unwrap();
        assert_eq!(first.event, Event::Io);
        assert_eq!(first.payload, 42);
        assert_eq!(first.class, Class::Interactive);
        assert_eq!(p.take().unwrap().class, Class::Utility);
        assert_eq!(p.take().unwrap().event, Event::Timer);
        assert_eq!(p.take(), None);
    }

    #[test]
    fn port_overwrites_oldest_and_counts_drops() {
        let mut p: Port<2> = Port::new();
        for i in 0..3 {
            p.post(Posting::new(Event::Io, i, Class::Standard, i as u64));
        }
        assert_eq!(p.len(), 2);
        assert_eq!(p.dropped(), 1);
        assert_eq!(p.take().unwrap().origin, 1);
        assert_eq!(p.take().unwrap().origin, 2);
    }
}
