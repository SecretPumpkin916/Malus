# Malus — just frontend over the mise task runner.
#
# Policy: mise owns the toolchain (nightly rust) and the single source of
# truth for every task body.  This justfile is the ergonomic front door:
# `just test`, `just hybrid`, `just run`.  Nothing here reimplements a task —
# each recipe delegates to `mise run <task>`, so the two managers can never
# drift apart.  If `just` is not installed, every command below also works
# directly as `mise run <task>`.

set shell := ["bash", "-uc"]

# Default: show what is available.
default:
    @just --list

# Install the pinned toolchain from mise.toml.
toolchain:
    mise install

# Host logic suites (contract, sched, fusion, SMP, ...).
test:
    mise run test

# Naming invariants + default kernel build.
check:
    mise run check

# Build the plain kernel ELF.
build:
    mise run build

# Boot the plain kernel and stream serial.
run:
    mise run run

# --- Hybrid-kernel experiment (v0.23) -------------------------------------

# Fuse seL4 + Zephyr + Redox + Malus into one manifest and print SMP topology.
hybrid:
    mise run hybrid-test

# Full green gate before a release.
release-gate: check test hybrid
    @echo "release gate: PASS"

# --- Legacy demos (one entry per variant) ---------------------------------
pi:
    mise run pi-test
pic:
    mise run pic-test
qos:
    mise run qos-test
slice:
    mise run slice-test
nice:
    mise run nice-test
preempt:
    mise run preempt-test
wait:
    mise run wait-test
lifecycle:
    mise run lifecycle-test
fork:
    mise run fork-test
cow:
    mise run cow-test
virtio:
    mise run virtio-test

# Build and run a real clang-built C program in ring 3.
c-build:
    mise run build-c
c-test:
    mise run c-test
c-demo:
    mise run c-demo
libc-demo:
    mise run libc-demo

# Clean every build tree and temp transcript.
clean:
    mise run clean
