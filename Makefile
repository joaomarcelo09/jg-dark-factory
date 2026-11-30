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
# A fresh release build of the workspace (iced, wgpu) needs a few GiB in target/ next to any
# existing build: checked first, with a clear error, so the build fails before it fills the disk.
MIN_PACKAGE_FREE_GIB ?= 4
package:
	@avail=$$(df -BG --output=avail "$(CURDIR)" | tail -1 | tr -dc '0-9'); \
	if [ "$$avail" -lt "$(MIN_PACKAGE_FREE_GIB)" ]; then \
	  echo "make package: only $$avail GiB free on $$(df --output=target "$(CURDIR)" | tail -1)" \
	       "— a release build needs about $(MIN_PACKAGE_FREE_GIB) GiB in target/." \
	       "Free some space (for example 'cargo clean --profile dev') and try again." >&2; \
	  exit 1; \
	fi
	cd packaging/arch && makepkg --force --noconfirm --cleanbuild

clean-package:
	rm -rf packaging/arch/src packaging/arch/pkg packaging/arch/*.pkg.tar.zst
