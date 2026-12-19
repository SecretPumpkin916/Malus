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
| `tests/kernel_core.rs` integration tests | 20 / 20 (incl. ceiling bypass regression + ABI translation) |
| `tools/malusctl.rs` userspace contract inspector | Pass |
| Full-tree naming audit (`mise run check`) | Zero hits |

```bash
mise run build   # Build
mise run run     # Boot and emit serial POST
mise run test    # Host-side contract + core tests
mise run check   # Naming + compilation audit
mise run all     # Everything
```

Build tasks live in `mise.toml`. There is no `Makefile`: one task runner, one source of truth.

---

## VII. Compatibility Layer (integrated)

`src/compat.rs` translates foreign calling conventions into the native Gate **before** dispatch. Two profiles map onto the same `Op` set:

| Profile | Convention | Mapping |
| :--- | :--- | :--- |
| `SysV` | rax = number; args in rdi/rsi/rdx/r10/r8/r9 | Stable low-range numbers → `Op`; unknown numbers rejected explicitly |
| `Mach` | BSD-side numbering plus a `0x1000_0000` trap range | Trap low byte → `Op`; BSD numbers mapped separately |

The iron law: **translation changes the shape of a call, never its authority.** Every translated call still passes through `gate::dispatch`; class ceilings, vow monotonicity and handle attenuation all apply. Unknown numbers return `BadOp`, never fall through to a native operation. The POST exercises both profiles and verifies unknown-number rejection.

### Internal-API surface

`src/kpi.rs` implements a second, orthogonal compatibility surface: the internal programming interface that device sources are commonly written against. `kmalloc`/`kzalloc`/`kfree`, `printk`, `request_irq`/`free_irq`, `ioremap`/`readl`/`writel`/`readb`/`writeb` — all resolve to native code. Allocation goes to the local arena, logging to the local console, IRQs to the local table and gates. The pure state machines live in `src/kpi_core.rs` and are host-tested.

`src/driver_sample.rs` is deliberately written using **only** that surface: it contains no arbiter, gate, domain or actor vocabulary. A device source written against the conventional API therefore drops in unchanged. The POST proves the full lifecycle: firmware writes the device ID → driver maps the register block, identifies hardware, allocates a ring, claims an IRQ → one delivery calls the driver handler → teardown releases everything. Delivery history survives teardown so diagnostics do not disappear with the resource.

This is a compatibility *surface*, not borrowed source. No foreign tree is linked, compiled or needed. Unknown allocation flags are rejected instead of silently ignored; duplicate IRQs are refused; a released vector frees its slot. Authority stays with the gate: the IRQ state machine and the domain ceiling are independent, and no device source can reach the latter through the former.

---

## VIII. Interrupts & Preemption (working)

The kernel runs a genuine preemptive scheduler. A periodic source drives an interrupt gate; the assembly entry saves the full register image, the dispatcher charges the arbiter and picks the next actor, and the restore path switches stacks.

**Interrupt source**: the Local APIC counter could be armed but its vector was never delivered under the emulated firmware configuration. The 8254 PIT channel 0 is used instead; the 8259 controller is remapped so IRQ0 lands on the kernel's timer vector. This source delivers reliably — verified at thousands of ticks with no faults.

**Switch mechanism**: the restore path pops the saved GPRs and returns through the frame's RIP slot. The Local APIC's `iretq`-based switch was abandoned: under emulation it restored a zero stack pointer and triple-faulted on the first actor transition. `ret` avoids that path entirely; a small assembly trampoline re-enables interrupts on entry because `ret` (unlike `iretq`) does not restore RFLAGS.

**Observability rule**: an interrupt can arrive in the middle of a formatted print. The `println!` machinery uses a shared cursor and is not reentrant, so actor progress is emitted through the raw serial writer only. With that rule, the scheduler runs thousands of ticks, thousands of switches, all admitted actors, zero faults.

**Remaining boundary**: this is a single-core scheduler. There is no timer calibration (the arbiter counts ticks, not wall time) and no SMP. An occasional early-boot fault (~1 in 5 runs) is still observed when the timer lands in the first-actor stack-switch window; steady-state runs are clean (20 s / 2539 switches with zero faults). This is a pre-existing scheduling race, not introduced by the user-mode work.

---

## IX. User-mode boundary (verified in the `user_demo` variant)

The Gate is no longer only callable from kernel code.  A ring-3 execution
entity runs a real user program and reaches the Gate through a hardware
cross-privilege path:

1.  **Page tables**: the boot map's PML4[0] carries U/S=1, but the kernel's
    1 GiB PDPT entry stays supervisor-only.  A dedicated user page in PDPT[1]
    is the only writable/executable low address for ring 3.  Kernel code is
    invisible to CPL 3 — the boundary is hardware, not a calling convention.
2.  **Entry**: cross-privilege `iretq` from `UserFrame` (RIP/CS/RFLAGS/RSP/SS)
    switches to the ring-3 stack and drops CPL to 3.  `EFER.SCE` enables
    `syscall`/`sysretq`.
3.  **Return**: `syscall` enters via the `LSTAR` MSR; `swapgs` + a tiny TCB
    move to a kernel stack; the frame is decoded in Rust and every recognised
    opcode is still routed through the native Gate.  Unknown opcodes return 0,
    never fall through to a kernel operation.  `sysretq` returns to ring 3.

The demo program issues three Identity calls with distinct markers
(0x1111 / 0x2222 / 0x3333), all echoed correctly by the kernel, then an exit
opcode.  Serial transcript:

```
[user] entering ring 3 via iretq
[syscall] n=1 op=2 arg=4369 cpl=0
[syscall] n=2 op=2 arg=8738 cpl=0
[syscall] n=3 op=2 arg=13107 cpl=0
[user] ring-3 program exited; syscalls=3 entered=1
```

`mise run build-user` / `mise run run-user` produce and boot this variant; the
default build keeps the preemptive kernel-actor scheduler untouched.

### Per-process address spaces (`space_demo` variant, verified)

`spaces.rs` builds two independent PML4 tables.  Each maps the supervisor
half identically (so kernel code and stacks survive a switch) while its user
page at 0x4000_0000 points at **different physical memory**.  Process A issues
three calls with markers 0x1111/0x2222/0x3333; on the third, the kernel
switches CR3 and rewrites the sysretq target to process B's entry.  B then
issues its own calls with markers 0xAAAA/0xBBBB:

```
[syscall] n=3 op=2 arg=13107 cpl=0
[user] switching CR3 to space1 (process B)
[syscall] n=4 op=2 arg=43690 cpl=0
[syscall] n=5 op=2 arg=48059 cpl=0
[user] ring-3 program exited; syscalls=5 entered=1
```

Both programs share the same virtual address but see different physical
pages — the isolation is enforced by the MMU, not by convention.
`mise run build-space` / `mise run run-space` boot this variant.

**TSS status (honest)**: `tss_core.rs` builds a correct 64-bit TSS and
descriptor, but this emulator rejects `ltr` with #GP even with a valid
descriptor.  The TSS is prepared but not active.  Consequence: a ring-3 fault
cannot reach a handler — the CPU has no ring-0 stack to push onto and raises
#STACK_FAULT during entry.  A TSS is therefore still required before user
faults can be diagnosed.  Kernel-mode demand paging is proven (§XX); user
faults and copy-on-write still wait on a working TSS `ltr`.

---

## X. Storage stack (verified)

`vfs_core.rs` implements a namespace over a fixed node array: directories and
files, absolute path resolution with bounded `..`, and permission checks that
use the same grant/attenuation rule as the rest of the kernel.  Traversal
requires EXEC on every directory; a read requires READ on the file itself.
Overlong names, root escapes and capacity overflow are refused, never
truncated.

`block.rs` is a 512-byte-sector device behind a FIFO request queue.  Each
write stores an FNV-1a checksum of the whole sector; each read verifies it and
reports corruption instead of serving garbage.  `storage.rs` wires the two
together: a file write goes through the queue to a sector, a read checks the
grant, then verifies the sector before handing bytes upward.

Boot self-check transcript:

```
[vfs]   create=1 write=Ok(()) read=16 bytes='mode=interactive' denied_write=true resolve=1 blocks=1
[vfs]   corruption detected=true count=1
```

The node and sector arrays live in `.bss` (a ~50 KiB stack frame would have
overflowed the 16 KiB boot stack) — a reminder that "pure logic" and "kernel
placement" are separate decisions.  Host tests cover path rules, grant
attenuation, checksum detection, queue ordering and bounded capacity.

**Boundary**: no on-disk superblock, no journaling or snapshots, no real
block driver yet; the device is a RAM image of sectors.  The namespace is a
single mounted tree, not a mount table.

---

## XI. ELF, syscalls and a bootable ISO (verified)

`elf_core.rs` is a real ELF64 parser: it validates magic/class/endianness/
type/machine, checks header and program-header sizes, rejects truncated or
out-of-bounds tables, and returns PT_LOAD segments.  A hand-built ELF image
is parsed byte-for-byte like a disk-loaded one would be.

`syscalls.rs` defines the shared ABI (RAX opcode, RDI/RSI/RDX arguments) and
a bounded descriptor table with per-open grants.  The kernel implements
OP_OPEN / OP_READ / OP_WRITE / OP_EXIT on top of the storage stack; unknown
opcodes return `u64::MAX`, never a plausible success.  The `elf_demo` variant
loads a user program from an ELF image; that program opens `/config`, reads
it, writes it to stdout, and exits:

```
[user] ELF loaded, bytes=392
[syscall] n=1 op=3 ...       [syscall] n=2 op=4 ...
[user] write: mode=interactive
[user] ring-3 program exited; syscalls=3
```

**Bootable ISO, no external tools.**  `tools/boot/` contains a 512-byte
stage-1 bootloader written from scratch: BIOS loads it from an El Torito
1.44m floppy image, it reads the kernel with CHS INT 13h, enters unreal mode
for 32-bit addressing, copies a pre-linked flat kernel to 0x200000 with one
`rep movsl`, and jumps to the entry.  `make_iso.py` (pycdlib) and
`build_iso.sh` assemble `malus.iso`; `mise run build-iso` / `run-iso` drive it.
QEMU booted from the ISO ran 9712 ticks / 1621 switches with zero faults,
contract assertions and storage self-check intact — the same path a
physical machine's BIOS will take.

A Multiboot header was deliberately **not** added: QEMU detects it and
switches to a raw-load path that breaks the PVH `-kernel` boot.  Our stage-1
parses the flat image directly and needs no bootloader protocol.

### UEFI path

`tools/uefi/` builds a PE32+ EFI application (`x86_64-unknown-uefi` target)
that embeds the same flat kernel.  UEFI hands us 64-bit long mode, so the app
copies the image to 0x200000, builds Malus's PML4/PDPT, loads CR3, sets SCE,
and jumps straight to `long_mode_entry` (0x200084) — no fragile long→protected
mode downgrade.  `make_uefi_img.py` builds a FAT12 image with the standard
`\EFI\BOOT\BOOTX64.EFI` path; `malus-uefi.img` is ready for `dd`/Rufus onto a
USB stick, and the ISO carries a second El Torito section (platform 0xEF).

**Verification honesty**: the EFI binary is a valid PE32+ EFI application
(machine 0x8664, subsystem 10, entry 0x1000) and the FAT12 structure parses
correctly.  End-to-end UEFI boot could **not** be verified in this QEMU/OVMF
build: OVMF exposes only BLK devices for the ISO (no FS0:), and its shell
dropped the first character of piped serial input.  This is a test-harness
limitation, not a proven kernel defect — but it means the UEFI path is
**unvalidated** until tried on real hardware.  Bring `malus-uefi.img` on a
USB stick; if it fails, the serial log will tell us exactly where.

**Boundary**: stage-1 assumes a fixed entry (0x200014) and a BIOS; the UEFI
app assumes a fixed `long_mode_entry` (0x200084).  Both carry a pre-linked
image, not a live ELF loader.  Output is COM1 serial; the `vbe_desktop`
variant additionally paints a Vintner desktop to the VBE framebuffer.

---

## XII. The shell (verified, `shell_demo`)

A real interactive workload, not another self-test that prints and stops.
`user_asm.rs::user_shell` is a ring-3 assembler program with a line editor
(echo, backspace, bounded 254-byte input) and eight commands.  It never
touches kernel memory: every byte in and out goes through the syscall ABI.

New opcodes close the loop: `OP_GETC` polls COM1 non-blockingly,
`OP_READDIR` streams newline-separated child names from the VFS, and
`OP_UPTIME` returns the raw TSC (deliberately not a wall clock).  The user
page grew from one 4 KiB frame to five — four for code/strings/buffers, one
for the ring-3 stack.  A subtle bug worth remembering: the `user_shell_end`
marker originally sat before the string constants, so the copy omitted them
and the shell printed NUL bytes.  The end marker now follows the data.

Verifying interactively (piped serial input is unreliable at 115200 baud):

```
malus> help        -> command list
malus> echo hello from ring3 -> hello from ring3
malus> ls          -> config / README / version
malus> cat /README -> Malus 0.1.0 - standalone Rust kernel
malus> version     -> 65536
malus> uptime      -> raw TSC cycles
malus> exit        -> kernel-side halt, zero faults
```

`mise run run-shell` boots it; the repo's CI drives the same path with
`expect`.  This is the point where the project stops being a kernel demo
and starts being a small system: boot media, filesystem, processes, a
privilege boundary, and a program a human can type at.

---

## XIII. Tier 2 foundations (verified)

Three "skeleton without flesh" subsystems got real logic this round, each
host-tested and wired into the boot self-check:

- **Recyclable heap** (`heap_core.rs` + `heap.rs`): boundary-tagged blocks
  with a USED bit, header/footer, first-fit and O(1) next / O(n) previous
  coalescing. The `GlobalAlloc` shim now actually calls `dealloc` — the old
  bump allocator's no-op is gone. A spin lock guards IRQ-time frees.
  `[tier2] heap_frees=1` in the boot transcript.
- **Physical frame allocator** (`pmm_core.rs`): bitmap over 4 KiB frames,
  frame 0 permanently reserved, hinted first-free scan, exact accounting.
  This is the substrate for demand paging, now exercised by the #PF repair
  path in §XX.
- **Snapshot codec** (`persist_core.rs`): versioned `MALUSFS1` image with a
  magic, sector count and FNV checksum. Encode/decode round-trips and refuses
  bad magic, version, truncation or corruption. This is the on-disk format a
  future block driver will write; the device behind `block.rs` is still RAM.

131 host tests pass. The three modules are pure logic, so the same source
compiles into the kernel and the test suite.

---

## XIV. Processes, paging state and shell integration (verified)

The tier-2 skeleton now has lifecycle logic, not just data structures:

- **Process table** (`process_core.rs`, 7 tests): bounded 16-slot table with
  Free/Ready/Running/Blocked/Zombie states, parent links, `fork` inheriting
  CR3+generation, `exec` bumping generation, `exit`/`wait` reaping exit codes.
- **VMM state machine** (`vmm_core.rs`, 8 tests): per-page Present/Absent/
  Swapped/Cow metadata, demand faults allocating frames, swap-out to snapshot
  slots, COW fault accounting. The policy is real; wiring it into hardware
  page-table entries is the next step.
- **Syscalls 9–12**: `fork` returns a child PID, `exec` replaces the image,
  `wait` reaps a child, `yield` is a real state transition. The shell grew
  `ps` (process table) and `fork` commands and they work end-to-end in ring 3:
  `fork` printed `2`, `ps` showed the table.

146 host tests pass. Boot self-check prints
`[tier2] ... procs=1 forks=1 pf=1`.

---

## XV. Storage bridge (verified)

`storage_bridge.rs` connects the block device to the snapshot codec:

- Dirty bitmap per sector, so `stage_dirty` queues only changed sectors —
  the exact workload the virtio-blk backend (§XX) flushes on commit.
- `commit_dirty` consumes an already-staged queue (call `stage_dirty` first)
  and clears the bits.  A bug where it staged internally as well caused a
  duplicate-stage panic; host tests caught it.
- `snapshot` / `restore` round-trip through the versioned MALUSFS1 codec,
  refusing corrupt images by checksum.  Host tests cover device I/O.
- Kernel self-check only exercises the lightweight state machine: `Device`
  is 32 KiB (64 x 512B sectors) on the stack, which blew the boot stack and
  hung startup.  Large devices belong on the heap or in a real driver.

179 host tests pass; boot self-check prints `[tier2] ... staged=2 dirty=2 pending=2`.

---

## XVI. Graphical desktop (VBE linear framebuffer, verified)

The graphics stack lives outside the kernel, in two sibling crates:

```
Malus (kernel glue)  ->  Vintner (desktop app)  ->  Cider (graphics library)
```

Cider's `gfx_core` is a host-tested 8-bit desktop engine: canvas primitives,
overlapping windows with focus/Z-order/minimise, hit-testing and a full
repaint path.  Vintner adds taskbar, launching and an event model.  The
kernel does no window management at all — it just hands Vintner a pixel sink.

The old VGA mode 13h backend produced vertical stripes under QEMU because of
its four-plane chain-4 memory layout.  The fix is architectural: the BIOS
stage-1 now calls VBE 2.0 **while still in real mode**, sets mode 0x105
(1024x768x8bpp, linear) and publishes the framebuffer geometry in a small
block at physical 0x5000.  `vbe.rs` decodes that block (7 host tests,
including the pitch-vs-width padding case); `desktop.rs` reads it, boots a
Vintner shell and writes each `(x, y, colour)` through a volatile sink into
the linear buffer.  No plane registers, no bank switching.

Verified end to end: `mise run desktop-shot` boots the dual-mode ISO and
captures the guest framebuffer via QEMU's monitor.  The 1024x768 screenshot
shows a clean blue wallpaper with three crisp windows — grey title bars,
a red focused title bar, white borders and the taskbar strip — **with no
stripes**.  This is a real desktop rendered on a real VBE framebuffer.

The kernel's boot stub already maps 0xC0000000-0xFFFFFFFF as a 1 GiB huge
page, so the typical LFB address (QEMU reports 0xFD000000) is reachable
without touching the page tables.  Mode 0x105 is 8bpp, one byte per pixel,
which is exactly Cider's `Canvas` format.

---

## XVII. ELF program execution (verified)

`elf_loader.rs` turns ELF64 bytes into a runnable image: parses PT_LOAD
segments via `elf_core`, rebases vaddr to a caller-supplied destination and
validates the entry point.  7 host tests.

`tools/make_elf.py` (in the Maluk repo) assembles `programs/hello.s` with
clang into a genuine ET_EXEC image at 0x4000_0000.  The `disk_exec` feature
embeds that ELF and loads it through `elf_loader` — the exact path a
disk-loaded binary will use once an ISO9660 reader exists.  Verified in QEMU:

```
[user] ELF program loaded: bytes=62 entry=+0x0
[user] entering ring 3 via iretq
hello from Maluk
```

`mise run hello` reproduces it.  Note: `sysinfo.s` has cross-section
RIP-relative relocations that the flat image format does not yet resolve.

---

## XVIII. Roadmap

1.  **Activate the TSS**: make `ltr` accepted by the target so a user-mode
    violation reaches a ring-0 fault handler instead of #STACK_FAULT.
2.  **Bootloader live ELF stage-2**: kernel-side PT_LOAD exec is proven (§XXI);
    move the same parser into the BIOS/UEFI stage so the kernel image itself
    is no longer a fixed flat blob.
2.  **Demand paging depth**: copy-on-write and per-process heap growth on top of the proven #PF repair path (§XX).
3.  **Timer Calibration & SMP**: Convert ticks to wall time; per-core APIC timers and run queues.
4.  **Compatibility Depth**: Validate both profiles against real userland programs, not just a call-number table.
5.  **Persistence Depth**: move the RAM checksummed device behind the virtio backend (§XIX), add an on-disk superblock, journaling and snapshots; wire virtio interrupts instead of polling.
6.  **Userspace Drivers**: Registry's `UserClient` equivalent carried via capability file descriptors; driver faults don't crash the kernel.
7.  **Formal Slices**: Machine-checked proofs for scheduling invariants, capability propagation, and the power state machine—rather than full-kernel verification.
8.  **Cultivar Releases**: Granny Smith (preemption) → Honeycrisp (isolation) → Pippin (persistence).

---

## XIX. Real virtio-blk disk I/O (verified under QEMU)

The storage stack now talks to a real disk, not just RAM sectors.  Three
layers, each host-testable on its own:

- **`pci.rs`** scans bus 0 through configuration-space ports `0xCF8/0xCFC`.
  The scan algorithm sits behind a `Config` trait, so a fake bus verifies
  discovery, BAR decoding and bus-master enable without hardware.
- **`virtqueue.rs`** owns the split-virtqueue layout.  The subtle part:
  legacy virtio PCI aligns the used ring to a **4096-byte boundary** —
  with 256 descriptors the descriptor table and avail ring occupy the first
  page and the used ring starts at `0x2000`.  Placing used immediately after
  avail yields an ISR that fires while the used index stays zero.  10 host
  tests cover alignment, descriptor chains, publish and reap.
- **`virtio_blk.rs`** encodes the request header, the three-descriptor chain
  (header / data / status) and the initialisation state machine over a
  `Regs` trait.  `IoRegs` uses BAR0 port I/O in the kernel; a fake register
  file replays the status sequence on the host.

`virtio_probe.rs` ties them together with one static 16 KiB DMA page:
legacy virtio takes a guest page-frame number, and the boot stub's identity
map makes virtual addresses equal physical ones below 1 GiB.  The probe
writes `MALUS-VIRTIO-BLK-OK` to LBA 42, reads it back and checks the bytes.

Verified with `mise run virtio-test`:

```text
[virtio] found virtio-blk at 00:04.0 bar0=0x0000c000 io=true
[virtio] device capacity: 2048 sectors (1024 KiB)
[virtio] write lba=42 len=19 -> Ok(19)
[virtio] read  lba=42 -> Ok(512)
[virtio] data='MALUS-VIRTIO-BLK-OK'
[virtio] round-trip: true
```

After the VM exits, the host-side raw image also contains the payload at
byte offset `42 * 512` — the write really reached the disk.  Requests are
synchronous (poll the used ring); interrupts and scheduler integration are
deliberate next steps.

---

## XX. Real #PF handling with instruction retry

The `pf_demo` variant turns a hardware page fault into a repairable event,
not a death sentence.  A dedicated `pf_entry` assembly gate saves the full
`Context`, forwards the error code (at `rsp+120`) and CR2 to Rust, and on
success restores the frame and `iretq`s back to the *faulting instruction*,
which re-executes against the freshly installed mapping.

- **`pf_core.rs`** decodes the five #PF flags and classifies each fault
  against a two-page high-half demand window at `0xFFFF_8000_0000_0000`.
  Only not-present, supervisor, data accesses inside the window qualify;
  protection violations, reserved-bit faults, user accesses and instruction
  fetches are rejected.  10 host tests.
- **`pf.rs`** owns a three-level bottom table chain under PML4[256] (the
  *first* high-half entry — PML4[511] is the last page) and a small
  `Pmm`-managed frame pool.  A mapped page gets `invlpg` before the retry.
  The subtle part was realising a negative high-half translation survives a
  wrong PML4 index no matter how many TLB flushes you do.
- The demo faults twice: a read on page 0 (read-only mapping) and a write on
  page 1 (writable mapping), then re-reads both.  `verdict: 1`, `mapped=2
  rejected=0`, and the magic value survives the retry.

Rejected faults reach `pf_unhandled`, which prints CR2, the error code and
all five decoded flags before halting — no infinite re-fault loop.  This is
the substrate for copy-on-write and per-process heap growth.  User-mode
demand paging arrived in §XXII once a working TSS was in place.

---

## XXI. Real multi-segment ELF exec

The old `elf_loader::load` flattened every PT_LOAD into one caller-supplied
buffer — fine for `make_elf.py`'s single 512-byte image, but not a real exec
path.  This variant parses a genuine two-segment ELF and installs each
segment as its own page:

- **`elf_map.rs`** turns segments into page-aligned tasks, splitting
  `filesz` (copy from file) from `memsz` (zero-fill bss tail), detecting page
  overlaps and requiring the entry point to lie in a non-writable file-backed
  segment.  17 host tests cover cross-page segments, unaligned vaddrs,
  separate segments, bss spans and all rejection cases.
- **`elf_exec.rs`** allocates a frame per task from a static PMM pool, fills
  file bytes then clears the bss tail, and calls `Space::map_user_page` to
  install U/S=1 entries with the segment's W/R bit.  Returns the ELF's real
  entry point for `enter_user_at`.
- **`make_multiseg.py`** builds a 232-byte ELF with code at `0x4000_0000` (R/X)
  and writable data at `0x4000_2000` (8 magic bytes + 248-byte bss).  A flat
  loader physically cannot run it: the segments are 8 KiB apart.

QEMU result: `segments_ok=1` (magic read from the data page, bss verified
zero from kernel mode after `switch(0)`), then ring 3 reads the data segment,
writes bss and prints `MULTISEG` through OP_WRITE before exiting cleanly.

Two bugs worth naming: reading the data page before switching CR3 hit the
boot identity huge page instead of the newly installed frame; and hand-encoded
`mov rax,[0x40002000]` used `00 20 40 00` (0x00402000) instead of
`00 20 00 40` — a byte-order slip that turned a segment read into a ring-3
protection fault.

---

## XXII. Working TSS and ring-3 demand paging

For a long time the TSS was "built but not loaded": `ltr` was skipped and the
comment blamed the emulator.  It was two bugs in our own encoding:

1. **`tss_descriptor` encoded SDM Figure 4-10 wrong.** The 16-byte 64-bit TSS
   descriptor scatters fields: `limit[15:0]` at bits 0–15, `base[15:0]` at
   16–31, `base[23:16]` at 32–39, type `0x9` at 40–43, present at 47,
   `limit[19:16]` at 48–51, `base[31:24]` at 56–63; the high qword holds
   `base[63:32]`.  The old code put type/P/limit-high in the high qword and
   shifted the whole low base 32 bits — `ltr` rightly raised #GP.
2. **`Tss` was `#[repr(C)]`, not packed.** The 4-byte `reserved0` field was
   followed by alignment padding, so `rsp0` landed at offset 8 instead of the
   SDM's offset 4.  `ltr` then loaded a garbage RSP0; the first ring-3 fault
   died with #SS→#DF before ever reaching `pf_entry`.  A host test reads back
   the raw bytes at offset 4 to pin this down.

With both fixed, `tss::init` really executes `ltr {selector 0x30}` and a
ring-3 interrupt switches to the dedicated ring-0 stack.  `pf_core::classify`
grew a `UserDemandMap` decision: a ring-3 (`PF_U=1`) not-present data fault at
`0x4000_5000..0x4000_6FFF` maps a U/S=1 page, writable only when `PF_W=1`.
`pf.rs` fills it from a second private `Pmm` pool and `invlpg`s it before the
retry.  `pf_entry` no longer diverts ring 3 to `pf_unhandled` — the same
save/dispatch/`iretq` sequence now serves both CPLs, with `iretq` itself
popping RSP/SS based on the saved CS RPL.

`user_pf_demo` is the proof: a ring-3 program reads unmapped page 5 (fault
ec=4 → read-only map → reads 0), writes unmapped page 6 (fault ec=6 → writable
map → stores `0xCAFEBABE`), reads it back, and reports both values through
`OP_IDENTITY`: `rdi=1` and `rdi=3405691582` (`0xCAFEBABE`), then exits.
`mise run user-pf-test` reproduces it.  16 host tests cover the policy;
6 cover the TSS layout and descriptor.

At first the demo placed both faults *before* any syscall because a fault
immediately after `sysretq` died with CS/SS swapped — `IP=0023` (a data
descriptor in CS!) and `SP=001b`.  That boundary issue is now fixed too, in
§XXIII.  The demo deliberately faults once on each side of a syscall so the
regression stays caught.

---

## XXIII. SYSRETQ segment order: the +16/+8 rule

The ring-3 entry path uses `iretq`, whose frame carries explicit CS and SS
values.  The syscall return path uses `sysretq`, which *derives* them from
`STAR[63:48]`.  We had implemented the 32-bit compatibility-mode rule
(`CS = base + 8`, `SS = base + 16`) and laid out the GDT with user code at
index 3 (`0x1b`) and user data at index 4 (`0x23`).  With `STAR[63:48]=0x10`,
a real 64-bit `sysretq` therefore loaded:

```
CS = 0x10 + 16 = 0x23   -> GDT index 4 = USER DATA (not executable!)
SS = 0x10 + 8  = 0x1b   -> GDT index 3 = USER CODE
```

QEMU's `-d int` caught it precisely: after the first syscall, the next #PF
arrived with `IP=0023:0x40000022` and `SP=001b:0x40004ff8`; the descriptor
cache showed `CS = 0023 ... CS64` and `SS = 001b ... DS`.  The selectors had
been swapped by the return path.  A subsequent `iretq` from that state raised
#GP(0x20) in the kernel.

The fix has two halves:

1. **GDT order** — user **data** moves to index 3 (`0x18`) and user **code**
   to index 4 (`0x20`) in `boot.rs`.  This is the canonical SYSRETQ-friendly
   layout; it also matches what a syscall's `STAR[47:32]=0x08` requires.
2. **STAR base** — `STAR[63:48] = 0x13`, i.e. the user-DS selector minus 8.
   Intel forces RPL 3 onto the derived SS while AMD copies it from the base;
   picking a base that already carries RPL 3 makes both agree on `SS=0x1b`
   and `CS=0x23`.

`gdt_core.rs` now owns the derivation (`sysret_selectors`, `USER_CS/SS`,
`SYSRET_BASE`) with compile-time asserts and 5 host tests, including one that
reproduces the old layout and proves the assertion would have failed.  The
user-paging demo was changed back to fault **before and after** a syscall;
`mise run user-pf-test` now exercises both `iretq` and `sysretq` segment
restore in one run.  Host suite: 260 tests green.

---

## XXIV. Copy-on-write: splitting a shared frame on the first store

Demand paging gave us not-present repair; COW needs the other half — a
*present* protection fault that must be repaired instead of rejected.  The
classifier in `pf_core` now treats a ring-3 store (`P=1, W=1, U=1`) inside the
COW window `0x4000_7000` as `Decision::CowWrite`; every other present fault is
still a hard rejection.  The glue re-checks the PTE so an address in the
window without the software bit cannot be abused.

The mechanism uses PTE bit 9 (AVL0, ignored by hardware) as the COW marker:

```
setup:   pt[7] = pt[8] = src_frame | PRESENT | USER | COW   (no WRITABLE)
store:   #PF(P=1,W=1,U=1) at page 7
repair:  new = cow_pool.alloc(); copy 4096 B src -> new
         pt[7] = new | (old flags & !COW) | WRITABLE; invlpg
retry:   iretq re-executes the store, now against the private frame
```

`cow_demo` (`mise run cow-test`) proves it end to end: ring 3 reads the shared
magic through VA A (`0x4000_7000`) and VA B (`0x4000_8000`), stores a new word
into VA A, then reports both views through `OP_IDENTITY`.  Serial output:

```
[pf] cow setup: two VAs -> one frame=2306048 magic=1234605616436508552
[pf]   cow copied vaddr=1073770496 old=2306048 -> new=2310144 slot=2
[syscall] n=1 op=2 rdi=16045690984503054900 ...   <- VA A: new word
[syscall] n=2 op=2 rdi=1234605616436508552 ...    <- VA B: original magic
[user] ring-3 program exited; syscalls=2 entered=1
```

VA B still sees the original magic after VA A was rewritten — the two views
have genuinely diverged.  This is the substrate a real `fork` needs: clone the
parent's PTEs with COW set, let either process write, copy only the touched
frames.  Host suite: 266 tests green, including 6 new COW classification/bit
tests.  §XXV wires that substrate into a real `fork`.

---

## XXV. Fork — copy-on-write across address spaces

`fork_demo` (`mise run fork-test`) turns the COW substrate into an actual
process split.  Two pieces that had been developed separately are now wired
together: `spaces.rs` can build multiple independent CR3 page tables (from the
`space_demo`), and `pf.rs` can repair a COW store (from `cow_demo`).  The new
`fork_core.rs` models the page-table semantics on the host; the glue makes it
real in hardware.

**What fork does here:**
1. `prepare_user()` builds **only space0** and installs the shared COW page
   (`0x4000_7000`, one magic frame, COW bit set, read-only) in its PT.
2. Ring 3 (space0) reads the magic, then issues `OP_FORK` (syscall 9).
   `spaces::fork_space(0)` builds a fresh space1 and clones every present user
   PTE from space0 — so both PTEs point at the **same** magic frame with COW
   set.  The child's code/stack PTEs are repointed at its own frames so
   `USER_VBASE` runs the child program.  `process_core::fork` registers PID 2
   with the child CR3 (a genuine independent address space, not a shared CR3).
3. The parent stores to the shared page: `#PF(P=1,W=1,U=1)` fires, `cow_copy`
   detects the active space via CR3, copies the frame into the private COW
   pool, and rewrites **only space0's** PTE to writable.  The parent now sees
   its new word; space1's PTE still points at the untouched original.
4. `OP_EXEC` (syscall 10) switches CR3 into space1 and resets the `sysretq`
   RIP to `USER_VBASE`.  The child reads the same VA and reports the **original**
   magic — proving the parent's write never leaked across the fork.

**Serial proof** (`mise run fork-test`):

```
[pf] fork cow page: space=0 frame=2306048 magic=1234605616436508552
[syscall] n=1 op=2 rdi=1234605616436508552 ...   <- parent: original magic
[fork] child space=1 cr3=2375680; child ready, pid=2
[pf]   cow copied vaddr=1073770496 old=2306048 -> new=2310144 slot=2
[syscall] n=3 op=2 rdi=18369614221520256751 ...  <- parent after write: new word
[fork] switched into child space=1
[syscall] n=5 op=2 rdi=1234605616436508552 ...   <- child: STILL original magic
[user] ring-3 program exited; syscalls=5
```

Two address spaces, one virtual address, two different physical frames — the
parent's write is invisible to the child.  That is copy-on-write `fork`.

`fork_core.rs` carries 14 host tests (shared frames, COW marking on both sides,
independent splits, refusal paths); the full suite is 280 tests green.

**Boundary:** single-core, sequential execution — the parent half runs, then
the child half, driven by syscall-triggered CR3 switches, not preemptive
scheduling.  There is no real `wait`/`exit` signalling between them yet, no
fork of the *whole* register/signal state, and the COW pool is a fixed 3-frame
boot reservation.  This is honest fork semantics for the memory image, not a
complete POSIX process.  The next section removes the "not preemptive" half of
that boundary by putting fork's independent CR3s under timer control.

---

## XXVI. Preemptive Ring-3 Scheduling

Fork gave us independent CR3 address spaces; `runtime.rs`/`arbiter.rs` gave us
a real timer-driven scheduler — but for years they were two halves that never
met.  The arbiter only scheduled ring-0 `actor_entry` number-crunchers (CS
0x08, one shared page table); fork's ring-3 children could only change address
space by *asking* via a syscall.  `preempt_demo` (`mise run preempt-test`)
finally wires them together: the PIT timer genuinely preempts two ring-3
processes, each with its own CR3.

The trap, and why it needed a new stub: the existing `timer_entry` restores
with `ret`.  That is correct for a ring-0 interrupt, whose CPU frame is three
words (RIP/CS/RFLAGS) and needs no privilege change.  An interrupt taken from
CPL 3 is different — the CPU switches to TSS.RSP0 and pushes **five** words
(SS/RSP/RFLAGS/CS/RIP).  Returning to ring 3 with `ret` would never reload
CS RPL or the user RSP.  `user_timer_entry` instead pushes the 15 GPRs to form
a full 160-byte frame in `sched_core`'s word order, calls Rust, then `iretq`s:
seeing RPL 3 on the saved CS, `iretq` pops SS/RSP as well and lands in the next
process.

`sched_core.rs` models the switch as a per-process frame table: each slot owns
20 words (15 GPRs plus the five-word `iretq` image) and a CR3.  A tick saves
the outgoing image, round-robins, and loads the incoming one.  The hardware
glue (`preempt.rs`) copies the incoming frame back onto the *same* ring-0 stack
(the stub returns on it) and switches CR3 — the kernel is identity-mapped in
every space, so the stack and stub stay live across the switch.  One CPU and an
interrupt gate (IF off) make it atomic without a lock.  No `swapgs`, no stack
use in the user program: the spinners only touch callee-saved `r12`, so the
timer can fire on any instruction and the whole register image round-trips.

**Serial proof** (`mise run preempt-test`):

```
[preempt] tick=1 from=0 to=1 r12=17592186044416 cr3=2310144   <- 0x1000... high word
[preempt] tick=2 from=1 to=0 r12=35184372088854 cr3=2281472   <- 0x2000... high word
[preempt] tick=3 from=0 to=1 r12=17592186044451 cr3=2310144
[preempt] tick=4 from=1 to=0 r12=35184372088903 cr3=2281472
```

Three properties fall out of this transcript at once.  `from`/`to` alternate
strictly 0↔1 with no voluntary yield: that is **real preemption**.  Each
process's `r12` advances monotonically inside its own high-word band and never
jumps to the other's: that is **full register-context isolation**.  Two stable,
distinct CR3s alternate: that is **address-space isolation**.  One bug in the
160-byte save/restore and the two streams would cross — the proof is
self-checking.

`sched_core.rs` carries 8 host tests (20-word frame round-trip, round-robin,
callee-saved isolation across switches, single-process and retire paths); the
full suite is 296 tests green.

**Boundary:** still one core.  The two spinners never call syscalls and never
exit — this proves the switch mechanism, not a full process system.  The
run queue is fixed at two slots and the round-robin has no priorities or
timeslice accounting (the arbiter's class/weight logic is not wired into this
path — §XXVII closes exactly that gap).  There is no `wait`/`exit`, no signal
delivery, no SMP.  It is an honest preemptive context switch between real
ring-3 processes on separate CR3s.

---

## XXVII. Weighted scheduling — the class contract meets the ring-3 path

The arbiter has always derived a weight from `Class` (Background 16, Utility
64, Standard 128, Interactive 256) and scheduled ring-0 actors by virtual
runtime.  The ring-3 preemptor, meanwhile, ran a plain round-robin.  The class
contract — Malus's founding idea — stopped at the privilege boundary.  §XXVII
carries it all the way into real address spaces.

Each `Slot` in `sched_core.rs` now holds a service class and a `vruntime`.  On
every tick the outgoing process is charged `SLICE*1024/weight` virtual runtime,
and the pick is the runnable slot with the **smallest vruntime**.  An
Interactive process accumulates vruntime 16× slower than a Background one, so
to keep their vruntimes aligned it must run 16× as often.  The 16:1 share is
not a policy bolted on top — it falls out of the accounting, exactly as CFS
derives share from `nice`.

**Serial proof** (`mise run qos-test`, `qos_demo` feature):

```
[qos] process0=Interactive(w256) process1=Background(w16)
[qos] expecting CPU share ~16:1, vruntime held equal
[qos] tick=1 from=0 cls=3 w=256 vr=0     to=1 shares=0/1    cr3=2723840
[qos] tick=2 from=1 cls=0 w=16  vr=0     to=0 shares=1/1    cr3=2695168
[qos] tick=3 from=0 cls=3 w=256 vr=4096  to=0 shares=2/1    cr3=2695168
[qos] tick=4 from=0 cls=3 w=256 vr=8192  to=0 shares=3/1    cr3=2695168
...
[qos] tick=7902 from=0 cls=3 w=256 vr=... to=0 shares=7437/465 cr3=2695168
```

`7437/465 = 15.994:1`, a 0.04% deviation from the ideal 16:1.  The first six
lines show the mechanism in the small: process 0 (Interactive) is picked again
and again (`to=0`) because its vruntime grows by only 4096 per tick, while
Background must accumulate 65536 before it wins a pick.  Over 7902 ticks the
two vruntimes stay aligned (the `vr` field converges) while the slice counts
diverge 16-fold — share derived from accounting, not hand-assigned.

`sched_core.rs` grows to 12 host tests: the weight table matches the contract,
illegal classes are refused, `charge` is exactly inverse to weight, and a
1700-tick simulation asserts the 16:1 share.  The original 8 frame/isolation
tests still pass unchanged — equal-weight classes degrade to stable
round-robin, so `preempt_demo`'s strict-alternation proof is preserved.  Full
suite: 300 tests green.

**Boundary:** still one core, two fixed processes.  The class is assigned at
install time by the demo, not declared through a syscall; there is no
re-nicing, no timeslice preemption within a class, no `wait`/`exit` (§XXVIII
adds those), no SMP.  This proves the QoS contract reaches the ring-3 switch
path, not that a full CFS scheduler exists.

---

## XXVIII. Process lifecycle — a ring-3 process can die

Fork creates address spaces, the timer preempts them, and vruntime weights
them — but until now a running process could never *exit*.  `process_core`
had a full `exit → Zombie → wait → reap` state machine and `syscalls.rs`
reserved `OP_EXIT`/`OP_WAIT`, yet both were host-only toys: the ring-3
spinners looped forever and the exit state machine was never connected to the
run queue.  The process-system trilogy (birth, scheduling, death) was missing
its last act.

`lifecycle_demo` completes it, and the exit is genuinely initiated by user
mode, not simulated by a kernel timer:

- The child spinner runs six rounds under normal timer preemption, then loads
  `0xFEEDFACEDEADBEEF` into rax and executes `int $0x80`.  The 0x80 IDT gate is
  **DPL 3**, so a CPL-3 process can actually reach it (a DPL-0 gate would #GP).
- The software trap pushes the same five-word CPU frame as the timer, so the
  exit stub reuses the 160-byte-frame / `iretq` discipline — but a software
  `int` needs no 8259 ack, unlike IRQ0.
- `lifecycle_core.rs` (host-testable) is the bridge: `exit(pid, code)` keeps
  the process-table entry as **Zombie** (so the code survives) while retiring
  the scheduling slot at once (so no tick resumes a dead process); `wait(parent)`
  reaps the Zombie, returns the code, frees the entry.  The timer and exit
  stubs share this one table — that is why a stray tick cannot resurrect the
  child.

**Serial proof** (`mise run lifecycle-test`):

```
[life] tick=1 r12=0x2000... cr3=2453504 runnable=2 exited=0   <- child preempted
[life] tick=2 r12=0x1000... cr3=2424832 runnable=2 exited=0   <- parent preempted
[life] tick=3 r12=0x2000... cr3=2453504 runnable=2 exited=0
[life] EXIT trap: code=18369614221520256751 current_pid=2     <- int 0x80, code
[life] process 2 -> Zombie (exit_code kept)
[life] parent wait reaped pid=2 code=18369614221520256751 match=1
[life] switched to surviving parent, runnable=1
[life] tick=4 r12=0x1000... cr3=2424832 runnable=1 exited=1    <- converged
...
```

`code = 0xFEEDFACEDEADBEEF` matches the recovered value exactly (`match=1`).
Over 9529 ticks: **zero faults, exactly one exit, one reap**, and all 9526
post-exit ticks report `runnable=1` — the dead process never runs again.
This is an honest lifecycle: the child dies by its own trap, the parent reaps
it through the real state machine, and the run queue provably converges.

`lifecycle_core.rs` carries 8 host tests (Zombie + slot retirement, code kept
until wait, double-exit refused, scheduling convergence, slot reuse, full
sequence) on top of the real `process_core`/`sched_core` pulled in by path.
Full suite: 328 tests green.

**Boundary:** one core, two fixed processes, the exit code is a constant in
the demo program.  The parent reaps synchronously inside the exit trap — no
parking `wait` (§XXIX adds exactly that); no signal delivery, no exit status
propagated to a shell, no SMP.  This proves the lifecycle state machine is
wired into the ring-3 switch path, not that a full POSIX process system exists.

---

## XXIX. Blocking wait — sleep, wakeup, and the resume loop

v0.17's parent reaped its child *synchronously inside the exit trap*: it never
slept, so `wait` was just a disguised fast path.  POSIX `wait` parks the caller
until a child actually dies.  For this step I went and read how a real kernel
does it — xv6's `wait`/`sleep`/`wakeup1` in `kernel/proc.c` (OSDI/xv6-public,
MIT 6.S081) — and replicated the mechanism on Malus's ring-3 path.

The xv6 lesson, mapped onto Malus:

- **`wait` is a `for(;;)` loop**: scan for a Zombie child; if found, reap and
  return its code.  Otherwise `sleep(chan)` — mark the caller SLEEPING, keep
  its frame, switch away, and on wakeup **re-scan**.  The loop makes spurious
  wakeups harmless.
- **`exit` calls `wakeup1(parent)`**: a dying process wakes whoever sleeps on
  its pid channel, flipping SLEEPING → runnable.
- **Lost-wakeup protection needs a lock on SMP**, because `sleep` must not let
  a wakeup slip between the condition check and the state change.  Malus is
  single-core and every transition runs inside an interrupt gate with IF off,
  so condition-check + sleep + wakeup are already atomic.  The lock simply is
  not needed — the small kernel's dividend.

`wait_core.rs` (host-testable, pulls in the real `process_core`/`sched_core`
by path) is the bridge.  `sched_core::Slot` gains `sleeping`/`chan`: a sleeping
slot keeps its 20-word frame and CR3 but is skipped by `pick_next` — xv6's
SLEEPING, distinct from the retired (UNUSED) slot of §XXVIII.  `wait` suspends;
`exit` marks Zombie, retires the dying slot and `wakeup(chan=pid)`; the glue
injects the exit code into the resumed parent's saved RAX.  No PIT runs in this
demo: everything is a voluntary `int $0x80`, so the sequence is deterministic.

**Serial proof** (`mise run wait-test`):

```
[wait] OP_WAIT from pid=1 child=2
[wait] parent SLEEPING on chan=2 frame preserved
[wait] switched away from slot=0 to slot=1
[wait] EXIT from pid=2 code=16045690984503098046   <- 0xDEADBEEFCAFEBABE
[wait] exit woke 1 waiter(s)                       <- the sleeping parent
[wait] wakeup: parent RUNNABLE, exit code injected into its RAX
[wait] parent wait_resume reaped child=2 code=16045690984503098046
[wait] parent resumed, recovered code via OP_IDENTITY: 16045690984503098046 match=1
```

The parent genuinely slept (switched away before the child exited), was woken
by the child's exit, re-scanned through the `wait_resume` loop, and read back
the exact code (`match=1`).  Over an 8-second run: **zero faults, each
lifecycle event exactly once**.  `match=0` or a missing wakeup would be
impossible to fake — the proof is self-checking.

`wait_core.rs` carries 8 host tests (suspend, frame-preserved wakeup, full
sleep→exit→resume→reap sequence, fast path, spurious-wakeup re-sleep, channel
matching, 20-word round trip).  Full suite: 356 tests green.

**Boundary:** one core, two fixed processes, code is a demo constant.  Reaping
still happens synchronously in the exit trap (the parent's `wait_resume` is
called by the kernel, not by a separately scheduled parent); a genuinely
blocking syscall that parks and is later re-entered by the scheduler, signal
interruption of sleep, and SMP lost-wakeup locking are out of scope.  This is
xv6's sleep/wakeup shape made real on ring 3, not a complete POSIX wait.

---

## XXX. Re-nicing — the class contract becomes mutable (one way)

`contract::Class` has always encoded a strict rule: `may_narrow_to(top, target)`
is `target <= top` — a process may lower its own class, never raise it.  The
arbiter enforced that for ring-0 actors and counted refused escalations, but
the ring-3 weighted scheduler introduced in §XXVII stored each process's class
once at install time.  A real CPU-share contract has to be *live*: workloads
change, and a batch job must be able to say "I'm background now" without a
reboot.

`nice_demo` closes that gap.  Both processes start Interactive (equal weight →
~1:1).  Process B then issues `int $0x80` with rax=OP_NICE(13), rdi=the target
class:

- `rdi=0` (Background): legal narrowing.  `sched_core::set_class` accepts it,
  and because `charge()` re-reads `slot.class` on every tick, B's vruntime
  starts growing 16× faster **on the very next tick**.  The observed slice
  ratio bends from 1:1 to ~16:1 with no restart.
- `rdi=3` (Interactive): escalation.  Refused by the P0 rule, `refused` goes
  to 1, and B's class stays Background.  A process cannot buy back priority it
  voluntarily gave away — the same one-way guarantee the arbiter has always
  had for ring 0, now enforced on the real ring-3 path.

**Serial proof** (`mise run nice-test`):

```
[nice] tick=1 ... slices=0/1 cls=3/3 refused=0          <- both Interactive, 1:1
[nice] OP_NICE pid=1 target=0 result=1 now_cls=0 refused=0   <- legal downgrade
[nice] OP_NICE pid=1 target=3 result=0 now_cls=0 refused=1   <- escalation refused
[nice] tick=2 ... slices=1/1 cls=3/0 refused=1
[nice] tick=3 ... slices=2/1 cls=3/0 refused=1
...
[nice] tick=7578 ... slices=7132/446 cls=3/0 refused=1       <- 15.99:1
```

Over 7578 ticks: zero faults, exactly two OP_NICE calls (one accepted, one
refused), and a final share of **7132/446 = 15.99:1** with `cls=3/0` and
`refused=1`.  The class change is visible to the next scheduling decision —
not a cosmetic field.  `sched_core.rs` grows 4 host tests (narrow-only, illegal
values, immediate charge change, live share shift); full suite 368 green.

**Boundary:** one core, two fixed processes, class changes are one-way and
only lower; no automatic timeslice-within-class, no priority inheritance, no
SMP.  This proves the QoS contract is *live* on ring 3, not that a complete
CFS/`nice(2)` implementation exists.

---

## XXXI. Timeslices within a class (weight-proportional quanta)

v0.16 gave each class a weight and v0.19 let it change at runtime — but scheduling still re-picked on **every** timer tick. With two equal-weight processes that means a context switch on every tick: a 20-word frame save/load plus, on the ring-3 path, a CR3 write that flushes the TLB. That is not scheduling, that is thrashing with extra steps. v0.20 adds real timeslices: the CPU is handed out in quanta, not ticks.

**Design.** `slice_ticks(class) = weight_of(class) / 16`, so Background=1, Utility=4, Standard=8, Interactive=16 ticks — the quantum length is proportional to the weight. `sched_core::tick_slice()` charges the outgoing slot's vruntime as before, then *keeps running the current process while its budget lasts*; only when the budget hits zero (or the slot sleeps/retires) does it `pick_next`. Because a heavy class's longer quantum charges more vruntime, the low-vruntime process that has been waiting wins the next pick — so a full round still delivers CPU in exact weight ratios. `Slot` gains `budget` (ticks left in the quantum) and `run` (consecutive ticks actually executed); on hand-off the incoming `run` is reset and the outgoing one is preserved, making the honoured quantum observable from the serial line. `tick()` is untouched — old demos keep their byte-for-byte behaviour.

**Serial proof** (`mise run slice-test`, two processes: Interactive quantum 16 / Background quantum 1):

```
[slice] tick=1  from=0 cls=3 quantum_run=1  to=0 switches=0 shares=1/0
...
[slice] tick=16 from=0 cls=3 quantum_run=16 to=1 switches=1 shares=16/0   <- full 16-tick quantum, first hand-off
[slice] tick=17 from=1 cls=0 quantum_run=1  to=0 switches=2 shares=16/1   <- Background's 1-tick quantum
...
[slice] tick=9487 from=0 cls=3 quantum_run=16 to=1 switches=1116 shares=8929/558
```

Over 9487 ticks: **zero faults**, Interactive's `quantum_run` reaches exactly 16 and Background's exactly 1, only **1116 switches** (one every 8.5 ticks — the theoretical 17-tick round / 2 hand-offs, to three digits), and the final share is **8929/558 = 16.0018:1**. The class contract survives chunking; the switch count collapses by ~8.5× versus the per-tick path. `sched_core.rs` grows 4 host tests (quantum map, 8-tick hand-off, switch-count collapse, preserved 16:1 with the 1-tick background quantum asserted inline); full suite 380 green. `qos_demo` (15.98:1) and `preempt_demo` (strict alternation) both re-verified with zero faults — no regression.

**Boundary:** one core, two fixed processes, quanta fixed at install time (re-nicing changes charge weight but not the current quantum mid-flight); no priority inheritance, no SMP, no I/O-driven preemption of a sleeping process. This proves timeslices are *real* on ring 3 — not a tick-counting cosmetic.

---

## XXXII. Priority inheritance (borrowed class, one-way declared)

v0.19 made class mutable but strictly one-way (P0: downgrade only), and v0.20 gave classes proportional timeslices.  Both assume a process's urgency is its own to spend.  It is not: when a low-priority process holds a mutex that a high-priority process needs, the waiter inherits the *problem* — it blocks while the owner crawls along on its tiny Background quantum.  That is priority inversion, and it is the last missing piece of the QoS family.  v0.21 adds the classic **priority inheritance protocol** (PIP).

**Design.** `pi_core.rs` holds a mutex with a bounded, priority-ordered wait queue.  When a waiter blocks, the owner's **effective** class becomes `max(owner declared, highest waiting class)` — it borrows the waiter's urgency so it can drain the critical section at high priority.  Three invariants make this safe:

- the **declared** class never moves up (P0 intact) — only `effective` is borrowed, and a user has no syscall to raise it;
- on unlock the borrow is **returned** (`restorations` counts it) and the lock is handed to the highest-class waiter;
- `sched_core::Slot` charges vruntime and refills timeslices from `effective`, so the borrow changes real CPU share and quantum length, not a cosmetic field.  `set_effective()` is kernel-only; `set_class()` stays one-way.

The ring-3 demo is the inversion itself: Low (Background, quantum 1) takes the lock first, then High (Interactive, quantum 16) contends.  The 0x80 trap sleeps High and borrows Interactive for Low; the timer shows Low's quantum jump 1→16 and its `effective=3` through the critical section; unlock returns the class and wakes High as the new owner.  The PIT is armed on Low's first `OP_LOCK` — starting it at ring-3 entry let High win the first tick and grab the lock, erasing the inversion (a bug caught and fixed during verification).

**Serial proof** (`mise run pi-test`, 0 faults):

```
[pi] LOCK pid=1 Acquired owner=1                      <- Low takes the lock first
[pi] timer armed after owner took the lock
[pi] LOCK pid=2 Blocked on owner=1 -> owner effective borrowed=3   <- inversion + borrow
[pi] LOW critical-section r12=...417 effective=3      <- owner runs at Interactive
...  (all 6 critical-section rounds report effective=3)
[pi] UNLOCK pid=1 effective returned=0 woke=2 boosts=1 restorations=1  <- borrow returned, High promoted
```

At the boost tick the trace reads `declared=0/3 effective=3/3 q=16/16` — Low's declared class stays Background while its effective class and quantum are those of Interactive.  `boosts=1 restorations=1`: the borrowed priority was returned exactly once, no leak.  `pi_core.rs` adds 9 host tests (acquire, recursive, block, borrow, return+handoff, highest-waiter wins, non-owner refusal, one-way declare, full queue); `sched_core.rs` adds 4 (effective init, boost changes charge without touching declared, floor, boosted quantum refill).  Full suite **401 green**.  `slice_demo` (16:1), `qos_demo` (15.99:1), `nice_demo` (refused=1) and `preempt_demo` (alternation) all re-verified with zero faults.

While fixing the boosted-quantum test, a latent v0.20 bug surfaced: when a quantum expired but the process was the only runnable one, `tick_slice` re-picked itself without refilling the budget — a 0-budget process re-decided every tick, the very thrash timeslices were meant to remove.  Fixed by refreshing the budget on the `next == cur` expiry path.

**Boundary:** one lock, two processes on two CR3s, one-level inheritance (no nested-lock chains or transitive boosts), no priority ceiling/protocol ceiling, no SMP.  This proves a borrowed class changes *real* scheduling on ring 3 — not that a complete RTOS priority-protocol suite exists.

---

## XXXIII. Transitive priority inheritance — the borrow crosses hops

§XXXII proved one-hop PIP: a high-class waiter lends its class to the lock owner.  That contract breaks the moment the wait chain is longer than one edge:

```
L (Background) holds lock A
M (Utility)    holds lock B, then blocks on A
H (Interactive) blocks on B
```

H cannot run until M drops B; M cannot run until L drops A.  A one-hop owner check boosts only M — L still crawls on its 1-tick slice while the whole chain waits.  §XXXIII closes the *transitive closure*:

```
effective(p) = max(declared(p), effective(w) for every w waiting on a lock p holds)
```

a fixed point over a finite hold/wait graph.  `pic_core.rs` (10 host tests) implements the graph with bounded locks/processes, propagates the borrow along every edge, cuts lock cycles instead of recursing forever (`detect_cycle`), and counts boosts/restorations as observable events.  Declared classes still never move up — P0 is intact; only the derived effective class travels.  Handoff on unlock goes to the waiter with the highest *effective* class (which may itself be borrowed from a deeper link).

`pic_demo` drives the chain on real ring-3 processes: L (Background, q1) holds A; M (Utility, q4) takes B, then the kernel injects virtual Interactive waiter H on B (a virtual slot — only two address spaces exist, but inheritance needs no CR3).  H boosts M (hop 1); M's wait on A carries Interactive a second hop to L.  Serial evidence (0 faults): `H waits B -> M eff=3`, `M waits A -> L eff transitively=3`, L's six critical rounds all `eff=3` with `q=16`, then `UNLOCK pid=1 self_eff=0` (L returned), `UNLOCK pid=2 lock=1 self_eff=1 restored=2` (M returned, H promoted).  Post-critical share returns to `7543/1885 = 4.0016:1` — Utility's natural weight over Background; the borrow is temporary by construction.  411 host tests; five prior demos (pi/slice/qos/nice/preempt) re-verified with zero regressions.

**Boundary:** two locks, two real CR3s plus one virtual waiter, transitive but no priority ceiling/protocol ceiling, no SMP.  This proves the borrow crosses multiple hops on the ring-3 path — not that a complete RTOS priority-protocol suite exists.

---

## XXXIV. The hybrid kernel — fusing personalities, and the SMP foundation

Up to XXXIII Malus was a single-core monolith with a microkernel discipline: one kernel, one design, refined mechanism by mechanism.  This chapter changes the *shape* of the project.  The goal is no longer to be a better monolith or a smaller microkernel, but to become an independent hybrid kernel that can absorb several kernel *personalities* and converge them into one image — adopting seL4's capability/IPC discipline, Zephyr's deterministic threads, Redox's userspace schemes, and Malus's own contract/QoS, while obeying a single rule set throughout.

Three operations, taken literally from the design brief:

1. **shared parts removed** — two personalities claiming the same subsystem slot are merged to one winner (`dedup`);
2. **distinct parts kept** — the union of every enabled personality's slots survives;
3. **surplus code pruned** — a slot no enabled personality requested is never emitted.

And the constraint that makes it *Malus* rather than a committee compromise: every contribution carries a service class using the same four discriminants as `contract::Class`.  Fusion may only keep a class that was actually contributed — it never invents a higher one — and ties resolve toward Malus, so the fused image converges toward Malus.  Out-of-range classes are rejected and counted, never clamped.  This is the same "illegal states unrepresentable" discipline as the five contracts, applied to kernel composition.

`fusion_core.rs` (13 host tests) makes this executable: `FusionTable::fuse(mask)` walks the enabled personalities' contribution tables, merges per slot by `(class, malus-first rank)`, and emits a `FusionManifest` with observable `contributed / deduped / pruned / contract_rejects` counters.  Tests prove dedup does not lose distinct slots, higher declared class beats Malus on a tie-break class, class is never invented, the empty mask prunes everything and is not bootable, and BSP-only subsystems stay visible via `smp_clean()` instead of being hidden.

The other half of the new direction is **multicore**.  `smp_core.rs` (19 host tests) is the pure logic of bringing application processors up from a PVH boot: LAPIC-id-to-slot topology with exactly one BSP, an `Absent -> Init -> Sipi -> Running -> Halted` state machine where illegal transitions are rejected and counted (a double SIPI or resurrected CPU cannot pass), per-CPU stacks and GDT/TSS slots, directed/broadcast IPI with an exact target mask, and per-CPU runqueues so a scheduling decision on one CPU cannot steal another's task.  Two genuine bugs surfaced while writing the tests: `install_bsp` took a stack *top* while `discover_ap` took a stack *base* (one convention now), and broadcast filtering excluded the BSP's state so an AP-to-BSP poke was silently dropped.

`hybrid_demo` ties both halves together on real hardware.  Serial evidence with `qemu -smp 4` (0 faults):

```
[hybrid] contributed=24 deduped=15 pruned=0 rejects=0
[hybrid] slot=scheduler owner=malus ...  slot=ipc owner=sel4 ...  slot=power owner=zephyr ...  slot=storage owner=redox ...
[hybrid] bootable=yes peak_cls=3 smp_clean=no(bsp-only slots)
[smp] LAPIC id=0 version=327700 (real MMIO read from BSP)
[smp] cpus=4 bsp=0; bring_up cpu=1/2/3 steps=2 state=running; illegal=0
[smp] runq cpu=0..3 isolated; ipi reschedule bsp->cpu1 mask=2
```

Note the manifest is not a fixed table: seL4 wins `ipc` (Interactive over Malus's Standard), Redox wins `storage` (Standard over Malus's Utility), Zephyr wins `power` (Interactive over Malus's Utility), while Malus keeps scheduler/memory/security/time by class or tie-break.  That is fusion doing real work — not Malus wearing four labels.

Engineering: `justfile` is added as the ergonomic front door over `mise`, which remains the single source of truth for the toolchain and every task body (`just test` delegates to `mise run test`); the two managers cannot drift.  443 host tests green, `mise check` PASS, five prior demos re-verified.

**Boundary, stated plainly:** PVH hands only the BSP to long mode.  The APs in this demo are physically present under `-smp 4` and their LAPIC IDs are read from real MMIO, but the INIT/SIPI/RUNNING transitions and runqueues are modelled in `smp_core`, not yet driven by a real AP trampoline with per-CPU GDT/TSS.  No ring-3 code is claimed running on an AP.  The real trampoline, capability-based IPC endpoints, and porting the personalities' actual code (not just their declared capabilities) remain the next steps.  This chapter proves the *composition rules* and the *SMP state model* — not that a second core is executing Malus instructions yet.

---

## XXXV. A real C toolchain — porting software, not hand-assembling demos

Everything before this section ran user code that was either a Rust blob
compiled into the kernel or a byte array assembled by a Python script. That
proves the privilege boundary. It does not prove you can **port software**:
there was no C compiler path, no libc, no way to turn a `.c` file into a
ring-3 program.

This section closes that gap with a real, if minimal, toolchain:

- `programs/c/malus.h` is the C declaration of the syscall ABI in
  `src/syscalls.rs`: `RAX` = opcode, `RDI/RSI/RDX` = args, `RAX` = return,
  `syscall` instruction, `DENIED = u64::MAX`. It exposes inline wrappers for
  `write`, `puts`, `uptime`, `identity`, `exit` and friends. It is freestanding:
  no std, no crt, no startup.
- `programs/c/hello.c` and `sysinfo.c` are genuine C programs. `hello` writes a
  string and exits; `sysinfo` calls `identity` and `uptime`, formats the
  64-bit values as hex with a stack buffer, and writes five separate messages.
- `tools/boot/link_elf.py` is a pure-Python ELF64 linker. This host has Apple
  clang (which emits real ELF64 x86-64 objects under
  `-target x86_64-unknown-none`) but no `ld`/`lld`/binutils. The linker parses
  section headers, symbol and relocation tables, collects `.text` and
  `.rodata.*`, resolves `R_X86_64_32`/`R_X86_64_32S`, and emits a static
  `ET_EXEC` with one `PT_LOAD` at `0x4000_0000`. Unsupported features (PIC,
  PLT/GOT, writable data, weak/common symbols) are rejected, not silently
  mis-linked. `tools/boot/test_link_elf.py` runs 34 host checks on the output
  (§XXXVI extends it to the two-segment libc image).
- `src/c_demo.rs` loads the linked ELF through the existing `elf_exec` path and
  enters it in ring 3. `mise run build-c` / `c-test` / `c-demo` drive the whole
  chain; `c-demo` greps the serial line for the C program's output so a silent
  crash cannot pass as success.

QEMU evidence (`mise run c-demo`):

```
[c] clang-built ELF: 166 bytes
[exec] entry=1073741824 pages=1 bytes=46
[syscall] n=1 op=1 rdi=1 rsi=1073741856 rdx=13
[user] write: HELLO FROM C
[syscall] n=2 op=0 rdi=0
[user] ring-3 program exited; syscalls=1 entered=1
```

`sysinfo` (889-byte ELF, 33 relocations resolved) adds:

```
[user] write: SYSINFO FROM C
[user] write: identity=    [syscall] n=3 op=2 ...
[user] write: 0x000000000001000
[user] write: uptime=      [syscall] n=6 op=8 ...
[user] write: 0x000000000261256
```

### The stack bug this exposed

The first C run entered ring 3 but printed nothing. Root cause was a real
address-space inconsistency that the hand-assembled demo had masked:
`spaces::build_all()` maps the user stack frame at `USER_VBASE + PAGE`
(0x4000_1000), while `enter_user_at()` set `RSP` from
`paging::user_stack_top()` (0x4000_4ff8) — a different, unmapped page. The old
multi-segment program used only absolute-address moves and never touched the
stack; any C function prologue (`push rbp; mov rbp, rsp`) faults immediately.
The fix adds `enter_user_at_with_stack(entry, stack_top)` so the exec path can
supply the address actually mapped. No existing demo changed behaviour; the C
programs run with the corrected stack.

### What this is and is not

It is a working path from C source to a running ring-3 program, with a real
compiler and a real linker. It is not a libc: there is no malloc, no printf
family, no writable `.data`/`.bss` segment, no static linking of third-party
code, no PIC, no dynamic loader, and images must fit in one page. The syscall
ABI is Malus's own, not POSIX or an external one — existing software cannot be recompiled
unchanged. Those are the next steps toward actually porting existing programs:
a wider ABI surface, writable data segments, and a minimal libc on top.

## XXXVI. A minimal libc — the first multi-object program

The one-page, single-object C toolchain of §XXXV could run a program but could
not support a library: no writable data, no second translation unit, no
formatter. This section removes all three limits.

**The linker grew up.** `tools/boot/link_elf.py` now emits two PT_LOAD segments
instead of one: R+X code at `0x4000_0000`, and R+W `.data`/`.bss` at
`0x4000_2000` (one page past the user stack, which `spaces::build_all()` maps
at `0x4000_1000`). It resolves R_X86_64_64 for `.data` pointers and `.rodata`
switch tables, R_X86_64_PC32 for local calls, and R_X86_64_PLT32 for
cross-object calls. Symbols are resolved through a global table, so `libc.o`
and `libc_demo.o` can call each other — the old linker assumed every symbol
lived in the one input object. `.bss` is NOBITS: `p_memsz > p_filesz`, and
`elf_exec::load_into_space` already zero-fills the tail. The kernel needed no
change; it had supported multi-segment exec since the elf_exec work.

**The libc is real, not a header of macros.** `programs/c/libc.c` owns
initialized globals (`libc_build = 24`, `libc_banner` pointing into `.rodata`
via a R_X86_64_64 relocation), zero-initialized globals (`errno`, `run_count`),
string routines, a bump allocator over a `.bss` arena, and a `printf`
supporting `%s/%d/%u/%x/%c` via `__builtin_va_list`. `libc_demo.c` is a second
translation unit that calls into it. QEMU serial proof:
```
libc demo: build=24 banner=MALUS libc v0.1
strlen(banner)=15 cmp=0
runs=2 errno=0
malloc heap=32 first=0xab
fmt u=4294967295 c=Z neg=-9223372036854775808
memcpy=COPY memcmp=0
```
`runs=2` proves a `.bss` counter was written twice from ring 3 and read back —
the writable data segment, end to end. `heap=32 first=0xab` proves the bump
allocator returned arena memory and an SSE-wide `memset` reached it. The last
two lines close a documentation gap: `%u/%c` had been claimed in the README
but were never implemented, and `memcpy/memcmp` were declared but never
exercised. Both are now real. The `neg=-9223372036854775808` line also proves
`%d` no longer overflows at `LONG_MIN` (negating it in signed long is UB).

**The bug behind two "honest limits", found and fixed.** The demo used to
avoid `malloc`+`memset` and keep `printf`'s buffer in `.bss`, because both
faulted silently in ring 3. The cause was not the linker, the stack frame,
or the page tables — it was a single boot omission: CR4 had only PAE (0x20),
without `OSFXSR` (bit 9) or `OSXMMEXCPT` (bit 10). clang -O2 lowers even a
32-byte `memset` to `movdqu`/`punpcklbw`/`pshufd`, and the va_list register
save area uses aligned SSE stores; any user-mode SSE op with OSFXSR clear
raises #UD, which this kernel had no handler for, so the task died with no
`#PF` and no serial output. Setting `CR4 = 0x620` at boot fixed both at once:
`malloc(32)` + `memset` now print `heap=32 first=0xab`, and `printf` is back
to a local stack buffer, hence reentrant. `free()` remains a no-op, as a
bump allocator deserves.

**Verification.** 34 host checks cover both the legacy one-segment images and
the new two-segment libc image; `mise run libc-demo` greps all six output
lines (including the `malloc`/`memset` SSE path, `%u/%c/LONG_MIN`, and
`memcpy/memcmp`) so a silent ring-3 crash cannot pass. No existing demo
changed behaviour.

This is the first Malus program that depends on a library rather than only on
syscalls. It is still not POSIX, not dynamically linked, and not portable C —
but it is the point where "port software over" stops being a slogan.

## XXXVII. A working directory — `cd` stops being a label

The shell had `cat` and `ls`, but no `cd`. Adding the command was the easy
part; the reason it had never existed is that **cwd was absent from every
layer**: `Vfs::resolve` accepted absolute paths only, `Process` had no cwd
field, and `syscall_dispatch` had no notion of a "current" directory to resolve
against. A `cd` that merely printed a new prompt would have been a lie, so the
path was built from the bottom up.

**VFS — `resolve_from(base, path, grant)`.** Absolute paths still ignore the
base and start at ROOT, so `cd /etc` and `cd subdir` share one code path;
`.`/`..` are handled with the same EXEC-traverse checks as before, and `..`
still cannot climb above root. `resolve(path, grant)` is now a thin wrapper
with `base = ROOT`, so existing callers do not change. A companion
`path_of(id, out)` walks the parent chain back to an absolute path for `pwd`.
Six host tests cover relative resolution, absolute-ignores-base, dotdot at
root, invalid base, and path rendering (12 VFS tests total).

**Kernel — two new opcodes.** `OP_CHDIR(16)` resolves against the current cwd
and commits the node only if it is a directory (`cd` to a file is refused);
`OP_GETCWD(17)` renders the cwd into a user buffer. `OP_OPEN` and `OP_READDIR`
now resolve through `resolve_from(cwd, ...)`, which is what makes `cat motd`
work after `cd /etc`. cwd is held as a VFS node id in the single ring-3
execution context — this demo has one shell process and `PROCS` is otherwise
empty, so a per-process field would be a fiction; a future multi-task
scheduler would move this one field into the current `Process`.

**Shell — `cd`, `pwd`, and relative `ls`.** `cd` with no argument means home
(`/`); `pwd` prints the live cwd; `ls` with no argument lists the cwd instead
of always listing `/`. The boot filesystem gains a real `/etc` directory with
`/etc/motd` so relative resolution has something to prove. `help` lists both
new commands.

**Verification — over a real PTY.** `mise run cd-demo` drives the shell with
`expect` and asserts `pwd` → `/`, `cd /etc` → `pwd` → `/etc`, `ls` → `motd`,
`cat motd` → `cd works: relative paths resolve`, `cd ..` → `pwd` → `/`,
`cat README` (relative, from root), and `cd nowhere` → `cd: no such
directory`. Piping bytes into `-serial stdio` does **not** work — QEMU polls
COM1 byte-by-byte and a pipe is not a terminal, so the shell never sees the
input and the GETC loop faults; that is a test-harness error, not a kernel
bug (a known trap, re-learned here). `run-shell` no longer claims piping
works. No regressions: `check`, 34 linker checks, `c-demo`, `libc-demo`, and
the VFS/syscall/process host suites all pass.

## XXXVIII. The desktop stops spinning — real time, real input

The VBE desktop had three symptoms that looked unrelated: it felt laggy, its
clock never tracked wall time, and fast keypresses vanished. They were one
bug. `desktop::run()` busy-polled the 8042 with `spin_loop` and repainted the
whole 1024×768 framebuffer for every byte; the 8259 masked every IRQ but
IRQ0, and the PIT — armed only in `start_preemption()` — was never touched on
the desktop path. No timer, no interrupts, no cadence: the CPU cooked while
the clock stood still and bytes arrived during a repaint got overwritten in
the 8042's one-byte buffer.

**A dedicated heartbeat, not the scheduler timer.** The obvious move —
reuse vector 0x20's `timer_entry` — is wrong: that stub saves an actor frame
and returns with `ret` after a context switch, but the desktop runs on the
boot stack with no `Runtime` installed. `desktop_timer_entry` (`int_asm.rs`)
is a separate ring-0 stub that preserves only caller-saved GPRs, calls
`desktop_timer_tick()` (bump jiffies + EOI), and returns with `iretq` to the
exact instruction it interrupted. `desktop::run()` now installs the IDT,
remaps the PIC, arms the PIT, points vector 0x20 at that stub, then `sti; hlt`s
once per tick.

**The PIT was ten times too fast.** `pit.rs` programmed divider 1193 with a
comment claiming ~100 Hz; the local calc tool gave 1193182/1193 = 1000.15 Hz.
A 14-second QEMU run had logged `uptime=100s` and a wall clock racing ahead.
The correct divider is 11932 (≈100 Hz). After the fix, the same window logs
`uptime=10s` and the clock advances one second per second. Two host tests in
`clock_core` lock the jiffy math to `PIT_HZ = 100`.

**Time: two clocks, kept separate.** `clock_core` is pure arithmetic —
BCD decode (`0x59 → 59`, bad nibbles → 0), jiffies→seconds/millis, uptime
formatting, RTC field decoding. `clock.rs` reads CMOS registers 0x00/02/04/
07/08/09/0x32 once, decodes UTC, and applies a single configurable offset
(UTC+8) for civil time. QEMU's CMOS holds UTC; the first run showed `01:15`
while the host read `09:15` — the eight-hour gap was the timezone, printed
as `[clock] wall=2026-12-19 09:16:23 uptime=10s` after the fix. Monotonic
uptime never consults the RTC and never jumps; wall time is allowed to jump
and is never used for scheduling.

**Input: queue first, decode later.** `input_core::ByteQueue` is a fixed
power-of-two SPSC ring whose push never blocks or allocates; the heartbeat
drains *all* pending 8042 bytes into key and mouse queues in one pass, with
the aux flag (status bit 5) captured before the data read so the source stays
unambiguous. `ScancodeDecoder` then runs outside the drain, handling break
codes, E0 escapes (keypad Enter), and function keys; Enter is a distinct
`Key`, not the old `b'\n'` folded into a character. `MouseDecoder` frames the
3-byte stream packet and resynchronises after a dropped header. A host test
reproduces the exact loss case — two bytes arriving during a repaint — and
proves both survive. 20 host tests total (11 clock + 9 input).

**Verified, with an honest boundary.** `mise run desktop-shot` and
`interactive_test.py` boot the ISO, inject F2 + `hello` through the QEMU
monitor, and capture the framebuffer: all five characters reach the Terminal
with zero faults. The on-screen Vintner menu-bar clock is still its own
simulated `9:41 + ticks` value — the kernel publishes real time on COM1 and
through `clock::wall_time()`, but making Vintner render it is a change inside
that crate, which belongs to the desktop workstream. This section stops at
the kernel boundary rather than quietly editing another workstream's files.

No regressions: `check`, 34 linker checks, `c-demo`, `libc-demo`, and the
clock/input host suites all pass. See README for the operating envelope.

## XXXIX. In One Sentence

**Kernels have never lacked mechanisms; they lack contracts.** This insight is Malus's starting point, but Malus does not intend to graft contracts onto someone else's tree—it establishes its own contracts, defines its own boundaries, and boots on its own.

*Malus is not a better anything. Malus is Malus.*