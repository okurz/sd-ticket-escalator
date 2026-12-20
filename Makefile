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

.PHONY: check-doc
check-doc: ## Check Rust documentation builds without warnings
	RUSTDOCFLAGS="-D warnings" $(CARGO) doc --locked --no-deps

.PHONY: check-yaml
check-yaml: ## Lint YAML assets
	yamllint .github/workflows/*.yml .github/dependabot.yml .mergify.yml .pre-commit-config.yaml .yamllint.yml contrib/kubernetes/*.yaml

.PHONY: check-actions
check-actions: ## Lint GitHub Actions workflows
	actionlint

.PHONY: check-manifests
check-manifests: ## Validate Kubernetes manifests against schemas
	kubeconform -strict -ignore-missing-schemas -summary contrib/kubernetes/*.yaml

.PHONY: check-static
check-static: ## Lint YAML, GitHub Actions workflows, and Kubernetes manifests
	@$(MAKE) -j check-yaml check-actions check-manifests

.PHONY: check-msrv
check-msrv: ## Check build with the minimum supported Rust 1.88.0 toolchain
	cargo +1.88.0 check --locked --all-targets

.PHONY: checkstyle
checkstyle: ## Run fast style and static analysis checks
	@$(MAKE) -j check-fmt check-clippy check-lock check-doc

.PHONY: coverage
coverage: ## Run tests with line coverage gate
	$(CARGO) llvm-cov --locked --all-targets --fail-under-lines 90

.PHONY: test
test: ## Run all tests with style, security, static checks
	@$(MAKE) -j test-unit checkstyle check-security check-static

.PHONY: setup-hooks
setup-hooks: ## Install pre-commit git hooks
	pre-commit install --install-hooks -t commit-msg -t pre-commit
