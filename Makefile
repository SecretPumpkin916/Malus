# Malus — build and run
#
# Targets:
#   make            build the kernel ELF
#   make run        boot it and stream the serial transcript
#   make test       run the contract suite on the host
#   make check      verify the naming invariants of the whole tree
#   make clean      remove build output

KERNEL := target/x86_64-malus/debug/malus
SERIAL := /tmp/malus-serial.txt

.PHONY: all run test check clean

all:
	cargo build

run: all
	@rm -f $(SERIAL)
	@timeout 10 qemu-system-x86_64 \
		-m 128M \
		-display none \
		-serial file:$(SERIAL) \
		-no-reboot \
		-kernel $(KERNEL) >/dev/null 2>&1 || true
	@cat $(SERIAL)

test:
	@rustc --test --edition 2021 src/contract/mod.rs -o /tmp/malus-contract-test
	@/tmp/malus-contract-test --test-threads=1

# The name is the point: this is a standalone kernel, not a branch of
# anything.  Fail loudly if a foreign kernel's name ever creeps back in.
check:
	@if grep -rin 'l[i]n[u]x' . --exclude-dir=target --exclude-dir=.git; then \
		echo "FAIL: foreign name found"; exit 1; \
	else \
		echo "PASS: tree is clean"; \
	fi
	@cargo build 2>&1 | grep -E '^error' && exit 1 || echo "PASS: builds"

clean:
	cargo clean
	@rm -f $(SERIAL)
