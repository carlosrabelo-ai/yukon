MAKEFLAGS += --no-print-directory

.DEFAULT_GOAL := help

.PHONY: build build-linux build-windows check clean fmt help install install-system lint package package-windows quality setup smoke test uninstall uninstall-system

help: ## Show available targets
	@echo "yukon - Available targets"
	@echo ""
	@grep -hE '^[a-zA-Z_-]+:.*## ' $(MAKEFILE_LIST) \
		| sort \
		| awk 'BEGIN {FS = ":.*## "} {printf "  %-17s %s\n", $$1, $$2}'

setup: ## Fetch crate dependencies
	@../.make/setup.sh

build: ## Debug build Linux binaries into target/debug/
	@../.make/build.sh

build-linux: ## Release build Linux binaries into target/release/
	@../.make/build-linux.sh

build-windows: ## Cross-compile Windows release binaries into target/release/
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

install-system: ## Install Linux binaries to /usr/local/bin (requires prior make build-linux)
	@../.make/install-system.sh

uninstall-system: ## Remove Linux binaries from /usr/local/bin
	@../.make/uninstall-system.sh

package: ## Build Linux .deb packages into dist/ (requires prior make build-linux)
	@../.make/package.sh

package-windows: ## Build Windows .zip packages into dist/windows/ (requires prior make build-windows)
	@../.make/package-windows.sh

smoke: ## Run end-to-end smoke test against Linux release binaries
	@../.make/smoke.sh

clean: ## Remove target/ and dist/
	@../.make/clean.sh
