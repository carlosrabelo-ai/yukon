MAKEFLAGS += --no-print-directory

.DEFAULT_GOAL := help

.PHONY: build build-linux build-windows check clean fmt help install lint package package-linux package-windows quality setup smoke test uninstall

help: ## Show available targets
	@echo "yukon - Available targets"
	@echo ""
	@grep -hE '^[a-zA-Z_-]+:.*## ' $(MAKEFILE_LIST) \
		| sort \
		| awk 'BEGIN {FS = ":.*## "} {printf "  %-16s %s\n", $$1, $$2}'

setup: ## Fetch crate dependencies
	@../.make/setup.sh

build: build-linux ## Alias for build-linux

build-linux: ## Release-build Linux binaries into target/release/
	@../.make/build-linux.sh

build-windows: ## Cross-compile Windows binaries into target/x86_64-pc-windows-gnu/release/
	@../.make/build-windows.sh

check: ## Type-check workspace with cargo check
	@../.make/check.sh

test: ## Run workspace unit and integration tests
	@../.make/test.sh

fmt: ## Format workspace sources with rustfmt
	@../.make/fmt.sh

lint: ## Run clippy with -D warnings
	@../.make/lint.sh

quality: ## Run formatting, clippy, tests, and dependency audits
	@../.make/quality.sh

install: ## Install Linux binaries to ~/.local/bin (requires prior make build-linux)
	@../.make/install.sh

uninstall: ## Remove Linux binaries from ~/.local/bin (sudo only if needed)
	@../.make/uninstall.sh

package: package-linux ## Alias for package-linux

package-linux: ## Build Linux .deb packages into dist/linux/ (requires prior make build-linux)
	@../.make/package-linux.sh

package-windows: ## Build Windows .zip packages into dist/windows/ (requires prior make build-windows)
	@../.make/package-windows.sh

smoke: ## Run end-to-end smoke test against Linux release binaries
	@../.make/smoke.sh

clean: ## Remove target/ and dist/
	@../.make/clean.sh
