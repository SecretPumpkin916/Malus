# Malus

> **Monolithic shape, microkernel discipline.**
>
> *monolithic shape, microkernel discipline*

`Malus 0.1.0 "Fuji"` · `x86_64-malus` · Pure Rust · Self-hosting · Proprietary ABI

---

## I. What This Is

**A standalone kernel.** Not a fork, patchset, module, or configuration profile of any existing kernel.

It has its own boot path (builds its own page tables, switches into long mode on its own), its own call gate, its own scheduling arbiter, its own resource tree, its own device power plane, its own diagnostic ring, and its own version lineage. There is no second kernel's name in the source tree, nor any dependency pointing to another source tree.

**Why insist on "standalone"**: If this were built as "a better fork of X," its ceiling would forever be that upstream's ceiling—inheriting its hardware matrix, interface conventions, release cadence, and historical baggage wholesale. Independence is not a posture; it is the prerequisite for defining one's own semantic boundaries.

**Name**: *Malus*, the botanical genus for apples. It rhymes with *that guy*, but that's just dry humor; the scientific name itself is restrained and precise—fitting for a kernel. Version codenames follow cultivars: Fuji → Granny Smith → Honeycrisp → Pippin.

---

## II. Three Iron Laws

1.  **Boundaries matter more than location.** Whether services share an address space is secondary; whether they can arbitrarily reach into each other's data structures is primary. The monolithic shape is retained, but subsystems may only cross well-defined contracts.
2.  **Never introduce a second parallelism mechanism.** If something can grow atop existing mechanisms, never build a new stovepipe. One declaration, one wait point, one power plane, one resource tree, one call gate, one diagnostic ring.
3.  **Illegal states must be unrepresentable.** Contracts are types, not comments. Privilege escalation, intent rollback, priority elevation, power-state skipping—these cannot even be expressed at the type level, rather than relying on runtime checks to "remember to block them."

---

## III. Architecture

```text
                        +---------------------+
                        |    Gate (ABI)       |  Sole entry point
                        +----------+----------+
                                   |
        +----------+----------+---+---+----------+----------+
        |          |          |       |          |          |
   +----v---+ +----v----+ +---v---+ +--v----+ +--v-----+ +-v------+
   | Arbiter| | Domain  | | Grant | | Vow   | | Port   | | Trace  |
   |Schedul.| |Res.Tree | |Handle | |Intent | |Compl.Pt| |Diag.Rng|
   +----+---+ +----+----+ +---+---+ +--+----+ +--+-----+ +--------+
        |          |          |       |          |
        +----------+----------+-------+----------+
                           |
                    +------v-------+
                    |  Registry    |  Device object tree + Power plane
                    +--------------+
                           |
                    +------v-------+
                    |  HAL / boot  |  Serial · Framebuffer · Page tables · Long mode switch
                    +--------------+
```

**Layering is cut by "contract / mechanism / hardware," not by "kernel mode / user mode."** The contract layer (`src/contract/`) depends only on `core`; the same source compiles into both the kernel image and host tests. The mechanism layer (arbiter, domain tree, registry, gate, trace) handles side effects. The HAL touches registers only.

---

## IV. Glossary

Malus uses its own vocabulary. This isn't a renaming game—names determine what boundaries you can conceive.

| Malus | Meaning | Conventions Deliberately Avoided |
| :--- | :--- | :--- |
| **Class** | Four-tier service levels: background / utility / standard / interactive | Splitting priority into five unrelated knobs |
| **ClassMap** | Weights, biases, channels, lines, interrupt offsets, and reclamation order derived from a single Class | Each layer defining its own priority scheme |
| **Arbiter** | Scheduling arbiter: accounts virtual runtime by weight and physically selects the next execution entity | Bypass policy modules |
| **Actor** | Execution entity: Class, handle, intent, and domain co-located | Scattering priority, permissions, and resources across multiple structs |
| **Handle / Grant** | Handle is authority; possession is authorization; derivation can only weaken | Global name tables + post-hoc identity checks |
| **Vow** | Monotonically narrowing intent declaration; commitments are irrevocable | Rule languages / filter bytecodes |
| **Domain** | A unified resource tree; child domains take the pointwise minimum of their parent | Separate trees per resource type |
| **Port / Event / Posting** | Single wait point; five sources unified; ordered by Class | Five readiness mechanisms, five wakeup paths |
| **Registry / Plane** | Live device object graph with three views: functional / physical / power | Passive device records + fragmented power mechanisms |
| **PowerState** | off → cold → doze → idle → awake; stepwise transitions | Skipping driver callbacks |
| **Gate / Invoke / Op** | Sole entry point; declarative opcodes | Miscellaneous control calls, per-subsystem entry points |
| **Trace** | Kernel-wide unified recording ring | Per-subsystem diagnostic silos |

---

## V. Five Contracts

| Contract | Invariant | Enforcement Site |
| :--- | :--- | :--- |
| **Class** | One declaration exports all-layer priority; can only narrow, never elevate; inherited by children | `Class::may_narrow_to`; arbiter counts `refused` |
| **Grant** | Cannot escalate; derivation yields subset only; closing revokes | `Grant::derive` returns `Option` |
| **Vow** | Monotonically narrowing; undeclared = full rights; declared = irrevocable | `Vow::narrow` returns `Option` |
| **Event** | Five sources unified into one Port; ordered by Class | `Port<N>` fixed-capacity ring; wakeup path is allocation-free |
| **PowerState** | Stepwise ascent/descent; skipping levels forbidden | `step_toward` / `up` / `down` are total functions; illegal transitions yield `None` |

**Domain ceilings cannot be caller-specified**—this was a real vulnerability caught and fixed in testing: early `DeclareClass` looked up the ceiling using a domain ID from the caller's arguments, meaning anyone could claim a permissive domain to bypass constraints. Now the ceiling is taken from the actor's own domain, with a dedicated regression assertion in `tests/kernel_core.rs`.

---

## VI. Verification

| Item | Result |
| :--- | :--- |
| `cargo build` produces ELF64 kernel image | Pass |
| QEMU bare-metal boot, full serial POST | Pass (banner, scheduling sequence, gate calls, power transitions, trace ring, contract assertions) |
| `src/contract/mod.rs` contract unit tests | 9 / 9 |
| `tests/kernel_core.rs` kernel core integration tests | 16 / 16 (incl. domain ceiling bypass regression) |
| `tools/malusctl.rs` userspace contract inspector | Pass |
| Full-tree naming audit (`make check`) | Zero hits |

```bash
make          # Build
make run      # Boot and emit serial POST
make test     # Host-side contract tests
make check    # Naming + compilation audit
```

**Setting expectations clearly**: This is a nascent standalone kernel, not a complete system capable of running applications. There is currently no interrupt controller driver, no timer preemption, no SMP, no demand paging for virtual memory, no persistent storage, and no userspace process loader. The POST exercises the kernel's own mechanisms, not workloads. These are roadmap items, not completed features.

---

## VII. Roadmap

1.  **Interrupts & Preemption**: Local APIC + timer; replace the `hlt` idle loop with true preemptive scheduling.
2.  **Execution Entity Isolation**: Demand paging, separate address spaces; upgrade Gate from in-kernel calls to true cross-boundary invocations.
3.  **Persistence Layer**: Storage stack with end-to-end checksums; scrubbing and snapshots self-heal silent corruption.
4.  **Userspace Drivers**: Registry's `UserClient` equivalent carried via capability file descriptors; driver faults don't crash the kernel.
5.  **Formal Slices**: Machine-checked proofs for scheduling invariants, capability propagation, and the power state machine—rather than full-kernel verification.
6.  **Cultivar Releases**: Granny Smith (preemption) → Honeycrisp (isolation) → Pippin (persistence).

---

## VIII. In One Sentence

**Kernels have never lacked mechanisms; they lack contracts.** This insight is Malus's starting point, but Malus does not intend to graft contracts onto someone else's tree—it establishes its own contracts, defines its own boundaries, and boots on its own.

*Malus is not a better anything. Malus is Malus.*