MAKEFLAGS += --no-print-directory

.DEFAULT_GOAL := help

.PHONY: build build-musl build-windows clean help quality release smoke test

help: ## Show available targets
	@echo "yukon - Available targets"
	@echo ""
	@grep -hE '^[a-zA-Z_-]+:.*## ' $(MAKEFILE_LIST) \
		| sort \
		| awk 'BEGIN {FS = ":.*## "} {printf "  %-15s %s\n", $$1, $$2}'

build: ## Build workspace (debug)
	@./.make/build.sh

build-musl: ## Cross-compile release binaries for x86_64-unknown-linux-musl
	@./.make/cross.sh musl

build-windows: ## Cross-compile release binaries for x86_64-pc-windows-gnu
	@./.make/cross.sh windows

release: ## Build workspace (release, size-optimized)
	@RELEASE=1 ./.make/build.sh

smoke: ## Run end-to-end smoke test against release binaries
	@./.make/smoke.sh

test: ## Run workspace tests
	@./.make/test.sh

quality: ## Run formatting, clippy, tests, and dependency audits
	@./.make/quality.sh

clean: ## Remove build artifacts
	@./.make/clean.sh
