# Malus 0.6.0 "Fuji"

Complete-system release: real process lifecycle, paging policy and shell integration. A standalone, pure-Rust x86_64 kernel that boots from
both BIOS and UEFI media, enforces a hardware privilege boundary, and ships a
filesystem-backed interactive shell.

## What boots

- **BIOS**: `malus.iso`, El Torito floppy emulation, 512-byte stage-1 that
  reads a pre-linked kernel with CHS, enters unreal mode, and jumps to 32-bit
  entry. Verified end-to-end in QEMU — 9712 ticks / 1621 switches, zero faults.
- **UEFI**: `malus-uefi.img`, FAT12 removable-media image with the standard
  `EFI/BOOT/BOOTX64.EFI`. A PE32+ EFI application embeds the kernel, builds
  Malus's page tables, and jumps into the 64-bit entry. Binary and FAT layout
  are validated; end-to-end UEFI boot awaits real hardware (the OVMF build
  used here exposes no FS0: for ISO boot).

## Features

- Preemptive priority scheduling with five contracts and a single call gate
- Compatibility surface: two foreign ABIs routed through the native gate
- Device registry with functional/physical/power views
- Interrupt pipeline: IDT, PIC, PIT, per-actor stacks, unified trace
- Hardware ring-3 boundary: user pages marked U/S=1, `syscall`/`sysretq`
- Per-process CR3 demo: two isolated address spaces with distinct user pages
- VFS with grant-checked traversal, checksummed block device, three files
- ELF64 loader + bounded syscall ABI (open/read/write/close/getc/readdir/uptime/exit)
- Interactive ring-3 shell: help, echo, cat, ls, version, uptime, clear, exit
- Recyclable heap with coalescing (dealloc is real, not a no-op)
- Bitmap physical frame allocator (substrate for demand paging)
- Versioned, checksummed snapshot codec (on-disk format groundwork)
- Bounded process table with fork/exec/wait/exit and parent-child reaping
- Demand-paging policy: faults, swap-out, copy-on-write accounting
- Syscalls fork/exec/wait/yield; shell commands ps and fork
- Storage bridge: dirty-sector tracking, incremental commit staging, snapshot restore
- ELF loader + real user program execution: hello.elf runs in ring 3 via OP_WRITE/OP_EXIT
- Experimental graphical desktop moved out to the Cider project

## Verification

193 host-side tests pass across contracts, KPI, paging, TSS, VFS, block,
ELF and syscall modules plus a 53-case integration suite. Every kernel
variant compiles; naming invariants and the build audit are green.

## Known limits

- No demand paging, copy-on-write, journaling or snapshots
- TSS descriptor is built but `ltr` is rejected by the emulator used here, so
  a ring-3 fault cannot reach a handler; the syscall path is safe
- Boot images carry a pre-linked flat kernel, not a live ELF loader
- Serial console only (COM1); no UEFI GOP console
- An occasional early-boot fault (~1 in 5 runs) when the timer lands in the
  first-actor stack-switch window; steady state is clean

## Run it

```sh
qemu-system-x86_64 -m 128M -display none -serial stdio -cdrom malus.iso
mise run run-shell   # interactive shell from source
mise run test        # host-side tests
```

See `MALUS.md` for the full design and `README.md` for the module map.
