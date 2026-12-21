MAKEFLAGS += --no-print-directory

.DEFAULT_GOAL := help

.PHONY: build build-linux build-windows check clean fmt help install lint package package-linux package-windows quality setup smoke test uninstall

help: ## Show available targets
	@$(MAKE) -C yukon help

setup: ## Fetch crate dependencies
	@$(MAKE) -C yukon setup

build: build-linux ## Alias for build-linux

build-linux: ## Release-build Linux binaries into target/release/
	@$(MAKE) -C yukon build-linux

build-windows: ## Cross-compile Windows binaries into target/x86_64-pc-windows-gnu/release/
	@$(MAKE) -C yukon build-windows

check: ## Type-check workspace with cargo check
	@$(MAKE) -C yukon check

test: ## Run workspace unit and integration tests
	@$(MAKE) -C yukon test

fmt: ## Format workspace sources with rustfmt
	@$(MAKE) -C yukon fmt

lint: ## Run clippy with -D warnings
	@$(MAKE) -C yukon lint

quality: ## Run formatting, clippy, tests, and dependency audits
	@$(MAKE) -C yukon quality

install: ## Install Linux binaries to ~/.local/bin (requires prior make build-linux)
	@$(MAKE) -C yukon install

uninstall: ## Remove Linux binaries from ~/.local/bin (sudo only if needed)
	@$(MAKE) -C yukon uninstall

package: package-linux ## Alias for package-linux

package-linux: ## Build Linux .deb packages into dist/linux/ (requires prior make build-linux)
	@$(MAKE) -C yukon package-linux

package-windows: ## Build Windows .zip packages into dist/windows/ (requires prior make build-windows)
	@$(MAKE) -C yukon package-windows

smoke: ## Run end-to-end smoke test against Linux release binaries
	@$(MAKE) -C yukon smoke

clean: ## Remove target/ and dist/
	@$(MAKE) -C yukon clean
