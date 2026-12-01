PREFIX ?= $(HOME)/.local
BINDIR ?= $(PREFIX)/bin

.PHONY: run build install test check lint fmt fmt-check clean android ios ios-sim

run:
	cargo run

build:
	cargo build --release

install: build
	mkdir -p $(BINDIR)
	install -m 755 target/release/dumbot $(BINDIR)/dumbot

test:
	cargo test

check:
	cargo check

lint:
	cargo clippy --all-targets -- -D warnings
	cargo clippy --no-default-features --all-targets -- -D warnings

fmt:
	cargo fmt

fmt-check:
	cargo fmt --check

clean:
	cargo clean

# The phone apps (mobile/build.sh), into mobile/dist.
android:
	mobile/build.sh android

ios:
	mobile/build.sh ios

ios-sim:
	mobile/build.sh ios-sim
