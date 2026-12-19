# Malus

<p align="center">
  <img src="assets/malus.png" alt="Malus mascot" width="320">
</p>

**Monolithic shape, microkernel discipline.** A standalone, pure-Rust, self-hosting kernel.

License: GPL-3.0-only. See [LICENSE](LICENSE).

For the full design, see [MALUS.md](MALUS.md).

```sh
mise run build        # Build kernel ELF
mise run run          # Boot and emit full serial POST
mise run test         # Host-side contract + core tests
mise run check        # Naming invariants + compilation audit
mise run hybrid-test  # Fuse 4 kernel personalities + probe SMP topology
# justfile mirrors every task: `just test`, `just hybrid`, `just check` ...
```

| Directory | Contents |
| :--- | :--- |
| `src/contract/` | Five contracts; pure `core`; same source compiles into kernel and host tests |
| `src/arbiter.rs` | Scheduling arbiter; physically selects execution entities by Class weight |
| `src/domain.rs` | Unified resource tree; child domains narrow pointwise |
| `src/registry.rs` | Live device object graph + three views + power plane |
| `src/gate.rs` | Sole call gate with proprietary opcodes |
| `src/kpi.rs` | Internal-API compatibility surface: `kmalloc`/`printk`/`request_irq`/`ioremap`/`readl`/`writel` bound to native facilities |
| `src/kpi_core.rs` | Pure state machines behind the surface (IRQ table, lock state, flag validation) — host-testable |
| `src/driver_sample.rs` | Externally-authored device source using only the published surface |
| `src/trace.rs` | Kernel-wide unified diagnostic ring |
| `src/boot.rs` | Boot annotations + 32→64-bit switch (`global_asm!`, no external assembly files) |
| `src/io.rs` | Serial port + framebuffer; `raw_*` writers are interrupt-safe |
| `src/idt.rs` | 256-gate IDT, device IRQ gates, timer gate |
| `src/pic.rs` / `src/pit.rs` | Remapped interrupt controller + periodic timer source |
| `src/runtime.rs` | Per-actor stacks, register contexts, preemptive dispatch |
| `src/paging_core.rs` / `src/paging.rs` | Pure page-table builder + user page installation (U/S boundary) |
| `src/user.rs` / `src/user_asm.rs` | Ring-3 entry (`iretq`), syscall transfer (`LSTAR`/`swapgs`), user demos |
| `src/spaces.rs` | Per-process PML4 tables; CR3 switch between isolated address spaces |
| `src/tss_core.rs` / `src/tss.rs` | 64-bit TSS and descriptor (prepared; `ltr` rejected by this emulator) |
| `src/elf_core.rs` | ELF64 parser + segment extraction, host-tested |
| `src/syscalls.rs` | Syscall ABI (open/read/write/close/getc/readdir/uptime/exit) + bounded fd table |
| `src/user_asm.rs` | User demos + interactive ring-3 shell (line editor, 10 commands incl. cd/pwd) |
| `tools/boot/` | 512-byte BIOS stage-1 + ISO/FAT12 builders (`build_iso.sh`) |
| `tools/uefi/` | PE32+ EFI application: flat-kernel handoff into `long_mode_entry` |
| `src/vfs_core.rs` | Pure namespace: inodes, absolute paths, grant-checked traversal |
| `src/block.rs` / `src/storage.rs` | Checksummed sector device + request queue, VFS backing store |
| `src/heap_core.rs` / `src/heap.rs` | Boundary-tagged recyclable heap + GlobalAlloc shim |
| `src/pmm_core.rs` | Bitmap physical frame allocator (demand-paging substrate) |
| `src/pf_core.rs` / `src/pf.rs` | #PF classification (host-tested) + kernel demand mapper with retry |
| `src/elf_map.rs` / `src/elf_exec.rs` | PT_LOAD → page plan (17 host tests) + real per-segment exec |
| `src/persist_core.rs` | Versioned, checksummed snapshot codec |
| `src/process_core.rs` | Bounded process table: fork/exec/wait/exit state machine |
| `src/fork_core.rs` | Host-tested fork page-table semantics (shared frames, COW, split) |
| `src/sched_core.rs` / `src/preempt.rs` | Per-process 20-word frame table + CR3 + class/vruntime weighting (host-tested) / ring-3 timer preemption glue |
| `src/lifecycle_core.rs` / `src/lifecycle.rs` | Host-tested exit→Zombie→wait→reap ↔ run-queue bridge / ring-3 `int $0x80` lifecycle demo |
| `src/wait_core.rs` / `src/blocking_wait.rs` | Host-tested xv6-style sleep/wakeup + `for(;;)` resume / ring-3 blocking-wait demo |
| `src/nice.rs` | Ring-3 re-nicing demo: OP_NICE downgrade shifts CPU share live, escalation refused |
| `src/vmm_core.rs` | Demand-paging policy: faults, swap, COW |
| `src/storage_bridge.rs` | Dirty-sector tracking + snapshot/restore policy |
| `src/vbe.rs` / `src/desktop.rs` | VBE linear framebuffer decode + Vintner desktop handoff |
| `src/clock.rs` / `src/clock_core.rs` | RTC wall clock + PIT monotonic ticks (host-tested core) |
| `src/input_core.rs` | PS/2 byte queue + scancode decoder (host-tested) |
| `tests/` | Host-side kernel core integration tests |
| `tools/` | Userspace contract inspection tool |

**Compatibility surface**: external device sources speak a conventional internal API (`kmalloc`, `kzalloc`, `kfree`, `printk`, `request_irq`, `free_irq`, `ioremap`, `readl`/`writel`, `readb`/`writeb`). The implementation is entirely native: allocations go to the local heap, log lines to the local console, IRQs through the local table and gates. The boot self-check probes an external source, claims an IRQ, delivers one interrupt, and tears it down (`[kpi] ...` in the serial transcript). No foreign source tree is linked or needed.

**Preemption**: working. A remapped 8259 + PIT channel 0 drive the timer vector; the dispatcher switches actors on their own kernel stacks via a `ret`-based path. Verified at thousands of ticks and thousands of switches with all admitted actors rotating and zero faults. The Local APIC timer is retained as a source but its vector is not delivered under the emulated firmware, so the PIT is the active source. On top of this, `preempt_demo` (`mise run preempt-test`) preempts **ring-3 processes** with their own CR3s via a separate `iretq`-based stub — see below.

**User mode**: `user_demo` proves a ring-3 program enters via cross-privilege `iretq`, issues three `syscall` calls through the Gate, and exits — zero faults. `space_demo` (`mise run run-space`) goes further: two processes with **independent CR3 tables** and distinct physical user pages share one virtual address; process A's third syscall switches CR3 into process B, whose different markers arrive intact. Isolation is enforced by the MMU.

**TSS active**: the 64-bit TSS descriptor follows SDM Figure 4-10 and the image is `packed` so RSP0 sits at byte offset 4 (plain `repr(C)` inserts padding and turns a ring-3 interrupt into #SS→#DF). `ltr` loads selector 0x30 successfully; ring-3 exceptions now arrive on the dedicated ring-0 stack.

**SYSRETQ segment order fixed**: in 64-bit mode `sysretq` loads CS from `STAR[63:48]+16` and SS from `STAR[63:48]+8` (the reverse of the 32-bit compatibility rule we had assumed). The GDT now places user **data** at index 3 (`0x1b`) and user **code** at index 4 (`0x23`), with `STAR[63:48]=0x13` so AMD keeps SS RPL=3 too. `gdt_core.rs` holds the derivation with 5 host tests and compile-time asserts; the user-paging demo now faults on *both* sides of a syscall to catch regressions.

**Copy-on-write**: `cow_demo` (`mise run cow-test`) maps two ring-3 VAs to one read-only frame with the PTE's software COW bit (bit 9). A store raises `#PF(P=1,W=1,U=1)`; `pf.rs` copies the 4 KiB frame into a private pool, rewrites only that VA's PTE to writable with COW cleared, and `iretq` retries. The other VA keeps the original magic — real view separation. `pf_core.rs` classifies COW stores with 6 new host tests.

**Real fork (copy-on-write across address spaces)**: `mise run fork-test` wires the COW substrate into an actual process split. `OP_FORK` clones space0's page table into a fresh space1 with its own CR3 — the child's COW PTE points at the *same* magic frame as the parent's. The parent writes, takes a private frame via a real `#PF`, and sees a new value; switching into the child (own CR3) shows the **original** value. Two address spaces, one virtual address, two physical frames — the parent's write never leaks. `fork_core.rs` models the semantics with 14 host tests; `spaces.rs` grows `fork_space`/`set_pte_in`/`active_space`, and `pf.rs` repairs the COW PTE in whichever space is active. Single-core, sequential (syscall-driven CR3 switches), not preemptive scheduling. See MALUS.md §XXV.

**Preemptive ring-3 scheduling**: `mise run preempt-test` closes the gap left by fork — the PIT timer now preempts two ring-3 processes, each with its own CR3, with no voluntary yield. A ring-3 interrupt pushes a five-word CPU frame, so the default ring-0 `timer_entry` (`ret`-based) cannot be used; `user_timer_entry` (`int_asm.rs`) builds a full 160-byte frame and returns via `iretq`, which reloads CS/RPL and the user RSP. `sched_core.rs` models the per-process frame table (20 words + CR3, round-robin) with 8 host tests; `preempt.rs` copies the incoming frame onto the shared ring-0 stack and switches CR3. The spinners only touch callee-saved `r12` (seeded with distinct high words), so the serial trace is self-checking: `from`/`to` alternate strictly (real preemption), each `r12` stays in its own band and advances monotonically (full register isolation), and two distinct CR3s alternate (address-space isolation). Two fixed slots, no priorities/timeslice accounting, no `wait`/`exit`, no SMP. See MALUS.md §XXVI.

**Weighted scheduling**: `mise run qos-test` (`qos_demo` feature) wires the class contract into the ring-3 path. Each `sched_core::Slot` carries a service class and a `vruntime`; on every tick the outgoing process is charged `SLICE*1024/weight` and the lowest-vruntime process is picked. Process 0 is Interactive (weight 256), process 1 is Background (weight 16) — Interactive accumulates vruntime 16× slower, so it must run 16× as often to stay aligned. The serial trace shows `shares=` climbing to **7437/465 = 15.994:1** over 7902 ticks (0.04% error), with each process's `vr` field converging and two distinct CR3s intact — share derived from accounting, not hand-assigned. `sched_core.rs` grows to 12 host tests (weight table, illegal-class refusal, inverse-weight charge, 1700-tick 16:1 simulation); `preempt_demo`'s strict-alternation proof is preserved because equal weights degrade to round-robin. Class starts fixed here; `nice_demo` below makes it mutable at runtime. No timeslice-within-class. See MALUS.md §XXVII.

**Process lifecycle**: `mise run lifecycle-test` (`lifecycle_demo` feature) completes the trilogy — fork creates, the timer schedules, and now a process can *die*. The child spinner runs six rounds under normal preemption, then executes `int $0x80` with `0xFEEDFACEDEADBEEF` in rax (the 0x80 gate is DPL 3, reachable from ring 3; a software trap needs no PIC ack). `lifecycle_core.rs` bridges the real `process_core` state machine to the run queue: `exit` keeps the entry as Zombie while retiring the scheduling slot immediately, `wait` reaps it and recovers the code. The serial trace shows `EXIT trap code=0xFEEDFACEDEADBEEF → process 2 Zombie → parent wait reaped match=1 → runnable 2→1`; over 9529 ticks there are zero faults, exactly one exit and one reap, and all post-exit ticks stay `runnable=1` — the dead process never resumes. 8 new host tests; full suite 328. Reaping is synchronous inside the trap (no parking `wait` syscall), no signals, no SMP. See MALUS.md §XXVIII.

**Blocking wait (`wait-test`)**: `mise run wait-test` (`wait_demo` feature) replaces the synchronous reap with real xv6-style `wait`/`sleep`/`wakeup` — studied from xv6's `kernel/proc.c` (MIT 6.S081). The parent calls `int $0x80` with rax=OP_WAIT and is marked SLEEPING: its 20-word frame and CR3 are preserved (`sched_core::Slot` gains `sleeping`/`chan`) but it is skipped by `pick_next` — xv6's SLEEPING vs UNUSED. The child later exits, `wakeup(chan=child_pid)` wakes the parent, and the kernel injects the exit code into the parent's saved RAX; the parent resumes, re-scans (`wait_resume`, the `for(;;)` loop), and reports the code via OP_IDENTITY. The trace shows `OP_WAIT → parent SLEEPING → switched away → EXIT → exit woke 1 waiter → wait_resume reaped → recovered code match=1`; zero faults, each event exactly once. No PIT runs here (everything is a voluntary trap, so the sequence is deterministic). Malus is single-core with IF off inside the gate, so sleep/wakeup needs no lock — the lost-wakeup protection xv6 gets from a spinlock is free here. 8 new host tests; full suite 356. See MALUS.md §XXIX.

**Re-nicing (`nice-test`)**: `mise run nice-test` (`nice_demo` feature) makes the class contract live. Both processes start Interactive (~1:1); process B issues `int $0x80` with rax=OP_NICE(13) twice — first `rdi=0` (Background, a legal narrowing, `result=1`), then `rdi=3` (Interactive, escalation, `result=0` refused, `refused=1`). `sched_core::set_class` enforces the P0 one-way rule (`target <= current`, from `contract::Class::may_narrow_to`), and because `charge()` re-reads the class every tick, B's share collapses immediately: the trace bends from 1:1 to **7132/446 = 15.99:1** with `cls=3/0`, 0 faults over 7578 ticks. A process cannot buy back priority it gave away. 4 new host tests; full suite 368. See MALUS.md §XXX.

**Timeslices (`slice-test`)**: `mise run slice-test` (`slice_demo` feature) ends the "switch every tick" thrash. `sched_core::tick_slice()` gives each class a quantum proportional to its weight — Background 1 tick, Utility 4, Standard 8, Interactive 16 — and keeps the current process on CPU until its `budget` is spent instead of re-picking on every tick. `Slot` gains `budget` and `run`; on hand-off the outgoing `run` is preserved so the serial line shows the quantum actually honoured. With Interactive (quantum 16) and Background (quantum 1), the trace shows `quantum_run=16/1`, only **1116 switches over 9487 ticks** (one every 8.5 ticks — a ~8.5× drop from the per-tick path), and a final share of **8929/558 = 16.0018:1**. The class contract survives chunking because the longer quantum also charges more vruntime, so the waiting light-weight process wins the next pick. `tick()` is untouched — `qos_demo` (15.98:1) and `preempt_demo` (strict alternation) both re-verified with zero faults. 4 new host tests (full suite 380); quanta are fixed at install time, no priority inheritance, no SMP. See MALUS.md §XXXI.

**Priority inheritance (`pi-test`)**: `mise run pi-test` (`pi_demo` feature) closes the QoS family with the classic PIP. A low-priority owner and a high-priority waiter meet at a mutex: `pi_core.rs` keeps a priority-ordered wait queue and, while High blocks, borrows its class into Low's **effective** class (`max(declared, highest waiter)`) — Low runs at Interactive to drain the critical section, then the borrow is returned on unlock and the lock is handed to the highest waiter. The declared class never moves up (P0 intact); `sched_core::Slot` charges vruntime and refills timeslices from `effective`, so the borrow changes real CPU share and quantum (Low's quantum jumps 1→16 during the boost). The ring-3 trace shows `LOCK pid=1 Acquired → LOCK pid=2 Blocked → owner effective borrowed=3 → six rounds effective=3 → UNLOCK effective returned=0 woke=2 boosts=1 restorations=1`, 0 faults. The PIT is armed after the owner takes the lock (arming at entry let High win the first tick — caught during verification). A latent v0.20 budget-refill bug was also fixed. 13 new host tests (full suite 401); one lock, two processes, one-level inheritance, no SMP. See MALUS.md §XXXII.

**Storage stack**: a VFS with grant-checked paths over a checksummed block device. The boot self-check creates a file, writes through the request queue, reads it back, refuses an unauthorised write, resolves the path, and detects an injected sector corruption — all printed as `[vfs] ...` and asserted. See MALUS.md §X.

**ELF, syscalls & ISO**: `elf_demo` loads a real ELF64 image into ring 3; the user program opens a file, reads it, writes it to stdout and exits through the syscall ABI. `malus.iso` is a bootable El Torito image built without GRUB or external ISO tools — a 512-byte stage-1 bootloader reads a pre-linked kernel via CHS, enters unreal mode, and jumps to 32-bit entry. `mise run build-iso` / `run-iso` build and boot it. QEMU from the ISO ran 9712 ticks / 1621 switches with zero faults.

**Real C toolchain (`c-demo`)**: `mise run c-demo` proves the "port software
over" path with programs compiled by **clang**, not hand-assembled bytes.
`programs/c/malus.h` is the C side of the syscall ABI; `hello.c` and `sysinfo.c`
are freestanding C programs. `tools/boot/link_elf.py` is a pure-Python ELF64
linker (no binutils, no lld on this host) that resolves R_X86_64_32 relocations
and emits a static `ET_EXEC` at `0x4000_0000`. The kernel loads that image
through the normal `elf_exec` path and enters it in ring 3. Serial evidence:
`[user] write: HELLO FROM C`, and from sysinfo `identity=0x1000`,
`uptime=0x261256` across 7 syscalls. `mise run build-c` compiles + links both
programs; `mise run c-test` runs 34 host checks on the linker. Along the way a
real address-space bug was found and fixed: the exec path's user stack lived at
a different virtual address than `enter_user_at()` assumed, so any C program
with a stack prologue faulted — the old hand-assembled demo never used a stack
and masked it. `enter_user_at_with_stack()` now lets the caller supply the
mapped stack. This is the first toolchain that can turn C source into a
runnable ring-3 program.

**Minimal libc (`libc-demo`)**: `mise run libc-demo` boots a genuine **two-object
C program** — `libc.c` + `libc_demo.c` — linked by the upgraded
`link_elf.py`. The linker now emits two PT_LOAD segments (R+X code at
`0x4000_0000`, R+W `.data`/`.bss` at `0x4000_2000`), resolves
R_X86_64_64/PC32/PLT32 relocations across objects, and zero-fills the `.bss`
tail. The libc provides `memset/memcpy/memcmp/strlen/strcmp`, a bump `malloc`,
`errno`, and a `printf` supporting `%s/%d/%u/%x/%c`. Serial evidence:
```
libc demo: build=24 banner=MALUS libc v0.1
strlen(banner)=15 cmp=0
runs=2 errno=0
malloc heap=32 first=0xab
fmt u=4294967295 c=Z neg=-9223372036854775808
memcpy=COPY memcmp=0
```
That proves initialized globals (`.data`), a cross-object pointer relocation,
cross-object calls, a va_list formatter, and a **written** `.bss` counter —
all in ring 3. `mise run c-test` now runs 34 host checks including the
two-segment libc image. The demo now also exercises `malloc(32)` +
`memset` (heap=32, first=0xab) and `printf` uses a local stack buffer, so it
is reentrant. Both were unblocked by enabling `CR4.OSFXSR`/`OSXMMEXCPT` at
boot: clang lowers even a 32-byte `memset` and va_list saves to SSE2, which
faulted in ring 3 as #UD without those bits. The demo also checks `%u`, `%c`,
`memcpy`/`memcmp`, and `%d` at `LONG_MIN` (signed negation would overflow).
Known limits: `free()` is a no-op; no FILE/POSIX/dynamic linking; no dynamic
loader.

**UEFI**: `malus-uefi.img` is a FAT12 image with `EFI/BOOT/BOOTX64.EFI` — `dd` it to a USB stick for UEFI machines. `tools/uefi/` builds a PE32+ EFI application that jumps into the kernel's 64-bit `long_mode_entry`. The ISO also carries a second El Torito UEFI section. The EFI binary and FAT structure are validated; end-to-end UEFI boot was not testable in this QEMU/OVMF build (no FS0: for the ISO, shell serial-input issues), so the UEFI path awaits real-hardware confirmation.

**Interactive shell**: `mise run run-shell` boots a ring-3 shell with `help`, `echo`, `cat <file>`, `ls`, `cd`, `pwd`, `version`, `uptime`, `clear` and `exit`. It reads COM1 through `OP_GETC` (a real PTY is required — piping bytes into `-serial stdio` does not work) and reaches files via `OP_OPEN`/`OP_READ`/`OP_READDIR` — the same grant-checked VFS the kernel uses. `cd` sets a per-context cwd through `OP_CHDIR`; `OP_OPEN`, `OP_READDIR` and `cat` then resolve relative paths against it (`Vfs::resolve_from`), and `pwd` renders it back via `OP_GETCWD`. The boot filesystem ships `/config`, `/README`, `/version` and `/etc/motd`. `mise run cd-demo` drives the shell over a real PTY and asserts `cd /etc` → `pwd` = `/etc`, `ls` lists the cwd, `cat motd` resolves relatively, `cd ..` returns to root, and a bad `cd` reports an error. This is the first workload that looks like a small operating system rather than a self-test.

**Tier 2 foundations**: the heap now recycles memory (`heap_core.rs`), a bitmap PMM manages 4 KiB frames (`pmm_core.rs`), and a versioned snapshot codec (`persist_core.rs`) gives the RAM filesystem a real on-disk format. 131 host tests; boot self-check prints `[tier2] heap_frees=... pmm_free=... snapshot=...`.

**Processes and paging**: `process_core.rs` gives real fork/exec/wait/exit lifecycle, `vmm_core.rs` models demand faults, swap and COW, and syscalls 9–12 expose fork/exec/wait/yield to ring 3. The shell has `ps` and `fork` commands. 146 host tests.

**Storage bridge**: `storage_bridge.rs` adds dirty-sector tracking, incremental commit staging and snapshot restore on top of the checksummed block device — the policy layer a disk backend plugs into. 179 host tests.

**Real virtio-blk I/O**: `pci.rs` scans configuration space, `virtqueue.rs` lays out a split vring with the legacy-PCI page alignment, and `virtio_probe.rs` drives a real QEMU virtio-blk disk: write LBA 42, read it back, verify the payload. `mise run virtio-test` reproduces it; the host disk image itself carries the bytes after the VM exits — genuine persistence, not a RAM simulation. 27 host tests cover the scan/ring/request logic.

**Real ELF programs**: `mise run hello` and `mise run sysinfo` boot a genuine ET_EXEC image in ring 3 via the ELF loader. Cross-section RIP-relative relocations resolved.

**Graphical desktop (VBE, verified)**: the graphics stack lives outside the kernel — Cider (library) and Vintner (desktop app). The BIOS stage-1 sets VBE mode 0x105 (1024x768x8bpp linear) in real mode and publishes the framebuffer geometry at 0x5000; `vbe.rs` parses it and `desktop.rs` paints a Vintner shell into it. `mise run desktop-shot` boots the ISO and captures `desktop.ppm` — clean windows, no VGA plane stripes.

**Interrupt-driven desktop clock + reliable input**: the desktop no longer busy-polls. `desktop.rs` installs the IDT, remaps the 8259, arms PIT channel 0 at a **correct 100 Hz** (divider 11932 — the old 1193 was 10× off and made every clock run at 1000 Hz), and repoints vector 0x20 at a dedicated ring-0 heartbeat stub that bumps a jiffy counter and sends EOI without touching the scheduler. The loop `sti; hlt`s and wakes once per tick. PS/2 bytes are drained into fixed SPSC queues by `input_core` (64-byte key + mouse rings), then decoded outside the drain — so a repaint can never overwrite the second byte of a mouse packet or lose a fast keypress; `ScancodeDecoder` handles E0 escapes and emits Enter as a distinct key rather than folding it into text. `clock.rs` reads CMOS/RTC (UTC) and applies a configurable UTC+8 civil offset; the serial line proves it live (`[clock] wall=2026-12-19 09:16:23 uptime=10s`) and `interactive_test.py` confirms F2 + `hello` reach the Terminal. 20 host tests (11 clock + 9 input) cover BCD decode, jiffy math, queue wraparound/overflow, E0 escapes, byte-loss and mouse resync. Known boundary: the on-screen Vintner menu-bar clock is still its own simulated `9:41 + ticks` value — making it read the kernel RTC is a Vintner-side change (that crate belongs to the desktop workstream).

**Transitive priority inheritance (`pic-test`)**: `mise run pic-test` (`pic_demo` feature) extends one-hop PIP into a two-hop chain. `pic_core.rs` models a bounded hold/wait lock graph whose effective class is the transitive closure `max(declared, effective(waiters))`; a borrow travels H→M→L across locks, cycles are cut rather than recursed, and handoff goes to the highest *effective* waiter. L (Background, q1) holds lock A; M (Utility, q4) takes B then blocks on A; a kernel-injected virtual Interactive waiter H on B boosts M (hop 1), and M's wait on A carries Interactive a second hop to L (hop 2) — L's six critical rounds run `eff=3` with `q=16`, then unlock unwinds `self_eff=0`→`self_eff=1 restored=2` with H promoted. 0 faults; post-critical share returns to Utility:Background 4.0016:1. Virtual H needs no CR3 (two address spaces only). 10 new host tests (full suite 411); two locks, no priority ceiling, no SMP. See MALUS.md §XXXIII.

**Hybrid kernel & SMP foundation (`hybrid-test`)**: `mise run hybrid-test` (`hybrid_demo` feature) starts the architectural turn from a single-core monolith toward an independent kernel that fuses several kernel *personalities*. `fusion_core.rs` (13 host tests) merges seL4 (capability/IPC), Zephyr (deterministic threads), Redox (userspace schemes) and Malus (contract/QoS) into one manifest: shared subsystem slots are deduplicated (24 contributions → 9 winners, 15 merged away), distinct slots are kept, unused ones pruned, and each contribution's service class obeys the `contract::Class` rule — fusion never invents a higher class and rejects out-of-range ones. The fused image is real, not a label: seL4 wins `ipc`, Zephyr wins `power`, Redox wins `storage`, Malus keeps scheduler/memory/security/time. `smp_core.rs` (19 host tests) models the multicore bring-up: LAPIC topology with one BSP, an `Absent→Init→Sipi→Running→Halted` state machine that rejects illegal transitions, per-CPU stacks/runqueues and directed/broadcast IPI. The `hybrid_demo` serial line reads the real BSP LAPIC ID from MMIO and prints the fused manifest plus a 4-CPU topology with isolated per-CPU runqueues — 0 faults. A `justfile` is added as a front door over mise (`just test` → `mise run test`); mise stays the single source of truth. **Honest boundary:** PVH hands only the BSP to long mode — the APs exist under `-smp 4` but their INIT/SIPI/RUNNING transitions are modelled, not yet driven by a real trampoline, and no ring-3 code runs on an AP. See MALUS.md §XXXIV.

**Current Boundaries**: the default build self-boots, runs contract self-tests, preempts between kernel actors, exercises the storage stack, loads an ELF user program, and runs a ring-3 shell. Both boot images carry a fixed pre-linked kernel image, not a live ELF loader. COM1 serial is the primary console; the `vbe_desktop` variant paints a Vintner desktop to a VBE linear framebuffer. Persistent storage works through the `virtio_probe` variant (legacy virtio-blk, one synchronous queue). The `pf_demo` variant proves real #PF handling: a fault repairs the page table and `iretq` retries the faulting instruction. The `user_pf_demo` variant proves ring-3 demand paging: a user program faults in two low-half data pages (one read-only, one writable) with a loaded TSS, then reads back both values through the syscall ABI. The `elf_exec_demo` variant installs a two-segment ELF (separate code and writable data pages, plus a zero-filled bss tail) as real per-segment page mappings and runs it in ring 3 — the flat single-page loader cannot do this. The `fork_demo` variant proves copy-on-write `fork`: a cloned address space with its own CR3 shares a COW page with the parent, and a write in one stays private to it. The `preempt_demo` variant preempts two ring-3 processes with separate CR3s via an `iretq` timer stub, proving real timer-driven context switches with isolated register frames — but only two fixed spinners. The `qos_demo` variant adds class-weighted scheduling on that same ring-3 path (Interactive/Background get a measured 16:1 CPU share from vruntime accounting) — but the class starts fixed there. The `nice_demo` variant lets a ring-3 process re-nice itself down at runtime (OP_NICE), shifting its CPU share live while escalation is refused — but narrowing is one-way. The `slice_demo` variant replaces per-tick re-picking with weight-proportional timeslices (Interactive 16 ticks, Background 1): the quantum is actually honoured on the wire, switches drop ~8.5×, and the 16:1 share survives — but quanta are fixed at install time, with no mid-flight length change or priority inheritance. The `lifecycle_demo` variant lets a ring-3 process voluntarily `int $0x80` to exit: the real exit→Zombie→wait→reap state machine retires its run-queue slot and the parent recovers its code — but reaping is synchronous inside the trap. The `wait_demo` variant adds xv6-style blocking wait: a parent really SLEEPs in `wait` and is woken by its child's exit with the exit code injected into its resumed frame — but sleep is still re-entered by kernel call, not a scheduler-parked syscall, with no signal interruption and no SMP. The `pi_demo` variant adds priority inheritance: a low-priority lock owner borrows a blocked waiter's effective class (quantum 1→16) to drain its critical section, then returns it on unlock — but it is one lock, one-level inheritance with no nested chains or SMP. The `pic_demo` variant makes the borrow transitive across a two-lock chain (H boosts M boosts L) with a virtual waiter — but there is no priority ceiling and no SMP. The `hybrid_demo` variant fuses four kernel personalities into one manifest and models a 4-CPU SMP topology with a real BSP LAPIC read — but only the BSP reaches long mode under PVH; the APs are modelled, not running ring-3 code, and there is no real SIPI trampoline, IPC endpoint implementation, or ported seL4/Zephyr source. There is still no *running* SMP. The user demo proves the privilege boundary but runs one fixed program. See MALUS.md §IX for the exact boundary.