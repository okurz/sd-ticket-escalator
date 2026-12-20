CARGO ?= cargo

.PHONY: help
help: ## Display this help
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) | sort | awk 'BEGIN {FS = ":.*?## "}; {printf "\033[36m%-30s\033[0m %s\n", $$1, $$2}'

.PHONY: all
all: help

.PHONY: build
build: ## Build the project
	$(CARGO) build --locked

.PHONY: test-unit
test-unit: ## Run all tests without coverage analysis and without style checks
	$(CARGO) test --locked --all-targets

.PHONY: check-fmt
check-fmt: ## Check Rust formatting
	$(CARGO) fmt --all --check

.PHONY: check-clippy
check-clippy: ## Run Clippy linting with warnings as errors
	$(CARGO) clippy --locked --all-targets -- -D warnings

.PHONY: tidy
tidy: ## Format code and fix linting issues
	$(CARGO) fmt --all
	$(CARGO) clippy --all-targets --fix --allow-dirty --allow-staged -- -D warnings

.PHONY: check-lock
check-lock: ## Verify Cargo.lock is in sync with Cargo.toml
	$(CARGO) metadata --locked --format-version 1 >/dev/null

.PHONY: check-security
check-security: ## Check dependencies for advisories, licenses, and banned crates
	cargo deny check

# aggregate targets

.PHONY: checkstyle
checkstyle: ## Run fast style and static analysis checks
	@$(MAKE) -j check-fmt check-clippy check-lock

.PHONY: checkstyle-all
checkstyle-all: ## Run all style and static analysis checks
	@$(MAKE) -j checkstyle check-security

.PHONY: test
test: ## Run all tests with style checks
	@$(MAKE) -j test-unit checkstyle-all

.PHONY: test-no-coverage
test-no-coverage: test ## Run all tests and style checks (no coverage gate yet)

.PHONY: test-with-coverage
test-with-coverage: test ## Alias for test

.PHONY: setup-hooks
setup-hooks: ## Install pre-commit git hooks
	pre-commit install --install-hooks -t commit-msg -t pre-commit
