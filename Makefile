SHELL := /usr/bin/env bash
.DEFAULT_GOAL := help

PG_TEST_CONTAINER ?= slovobot-pro-pg-test
PG_TEST_NET ?= slovobot-pro-test-net

.PHONY: help fmt lint test test-unit docker-build compose-check secrets clean-test

help: ## Show available targets
	@grep -E '^[a-zA-Z0-9_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  %-16s %s\n", $$1, $$2}'

fmt: ## Check Rust formatting (native cargo)
	cargo fmt --all -- --check

lint: ## Run strict clippy lints (native cargo)
	cargo clippy --all-targets --all-features -- -D warnings

test-unit: ## Run unit & renderer tests (no Postgres required)
	cargo test --lib --tests

test: ## Run full test suite (requires DATABASE_URL pointing to Postgres 19)
	cargo test --all-targets --locked

docker-build: ## Build production hardened Docker image
	docker build -t slovobot-pro:local .

compose-check: ## Validate docker-compose.yml and compose.prod.yml syntax with dummy env
	POSTGRES_PASSWORD=dummy TELOXIDE_TOKEN=dummy docker compose -f docker-compose.yml config --quiet
	POSTGRES_PASSWORD=dummy TELOXIDE_TOKEN=dummy SLOVOBOT_IMAGE=ghcr.io/example/slovobot-pro:v0.1.0 docker compose -f compose.prod.yml config --quiet

secrets: ## Scan tracked and unignored files, report filenames only
	@status=0; git grep --untracked -lE '(gh[pousr]_[A-Za-z0-9]{20,}|sk-[A-Za-z0-9]{20,}|[0-9]{8,10}:AA[A-Za-z0-9_-]{30,}|-----BEGIN [A-Z ]*PRIVATE KEY-----)' \
		|| status=$$?; test "$$status" -eq 1

clean-test: ## Clean up temporary test Postgres container and network
	-docker rm -f $(PG_TEST_CONTAINER) >/dev/null 2>&1 || true
	-docker network rm $(PG_TEST_NET) >/dev/null 2>&1 || true
