# Malus

**Monolithic shape, microkernel discipline.** A standalone, pure-Rust, self-hosting kernel.

For the full design, see [MALUS.md](MALUS.md).

```sh
make          # Build kernel ELF
make run      # Boot and emit full serial POST
make test     # Host-side contract tests
make check    # Naming invariants + compilation audit
```

| Directory | Contents |
| :--- | :--- |
| `src/contract/` | Five contracts; pure `core`; same source compiles into kernel and host tests |
| `src/arbiter.rs` | Scheduling arbiter; physically selects execution entities by Class weight |
| `src/domain.rs` | Unified resource tree; child domains narrow pointwise |
| `src/registry.rs` | Live device object graph + three views + power plane |
| `src/gate.rs` | Sole call gate with proprietary opcodes |
| `src/trace.rs` | Kernel-wide unified diagnostic ring |
| `src/boot.rs` | Boot annotations + 32→64-bit switch (`global_asm!`, no external assembly files) |
| `src/io.rs` | Serial port + framebuffer |
| `src/heap.rs` | Proprietary fixed-size arena allocator |
| `tests/` | Host-side kernel core integration tests |
| `tools/` | Userspace contract inspection tool |

**Current Boundaries**: Can self-boot and run kernel mechanism self-tests; no interrupt preemption, SMP, demand paging, persistent storage, or userspace loader yet. See MALUS.md §VII for the roadmap.