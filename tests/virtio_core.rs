// SPDX-License-Identifier: GPL-3.0-only
//! Host-side integration test for the virtio storage stack.
//!
//! Pulls the same modules compiled into the kernel via `#[path]`, so the
//! PCI scan, virtqueue ring maths and virtio-blk request layout are all
//! exercised on the host without booting QEMU.
//!
//! Run: rustc --test --edition 2021 tests/virtio_core.rs -o /tmp/malus-virtio && /tmp/malus-virtio

#[path = "../src/block.rs"]
mod block;
#[path = "../src/pci.rs"]
mod pci;
#[path = "../src/virtqueue.rs"]
mod virtqueue;
#[path = "../src/virtio_blk.rs"]
mod virtio_blk;
