.PHONY: build test lint fmt package e2e doctor clean-package

build:
	cargo build --workspace --locked

test:
	cargo test --workspace --locked

lint:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --locked -- -D warnings

fmt:
	cargo fmt --all

e2e:
	cargo run --locked -p df-cli --bin dark-factory -- e2e --dry-run

doctor:
	cargo run --locked -p df-cli --bin dark-factory -- doctor

# Builds the Arch package from this checkout: packaging/arch/dark-factory-*.pkg.tar.zst
package:
	cd packaging/arch && makepkg --force --noconfirm --cleanbuild

clean-package:
	rm -rf packaging/arch/src packaging/arch/pkg packaging/arch/*.pkg.tar.zst
