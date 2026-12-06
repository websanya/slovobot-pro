SHELL := /usr/bin/env bash
.DEFAULT_GOAL := help

RUST_DEV_IMAGE ?= slovobot-pro-dev:local
PG_TEST_CONTAINER ?= slovobot-pro-pg-test
PG_TEST_NET ?= slovobot-pro-test-net
PG_TEST_URL ?= postgres://slovobot:testpass@postgres:5432/slovobot_test

.PHONY: help fmt lint test test-unit test-docker docker-build compose-check secrets clean-test

help: ## Show available targets
	@grep -E '^[a-zA-Z0-9_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  %-16s %s\n", $$1, $$2}'

fmt: ## Check Rust formatting (native cargo)
	cargo fmt --all -- --check

lint: ## Run strict clippy lints (native cargo)
	cargo clippy --all-targets --all-features -- -D warnings

test-unit: ## Run unit & renderer tests (no Postgres required)
	cargo test --lib --tests

test: ## Run full test suite (requires DATABASE_URL pointing to Postgres 17)
	cargo test --all-targets --locked

docker-build: ## Build production hardened Docker image
	docker build -t slovobot-pro:local .

compose-check: ## Validate docker-compose.yml syntax with dummy env
	POSTGRES_PASSWORD=dummy TELOXIDE_TOKEN=dummy docker compose config --quiet

secrets: ## Run secret pattern hygiene check on tracked files
	@! grep -rnE '(gh[pousr]_[A-Za-z0-9]{20,}|sk-[A-Za-z0-9]{20,}|[0-9]{8,10}:AA[A-Za-z0-9_-]{30,}|-----BEGIN [A-Z ]*PRIVATE KEY-----)' \
		--exclude-dir=.git --exclude-dir=target --exclude-dir=data .

clean-test: ## Clean up temporary test Postgres container and network
	-docker rm -f $(PG_TEST_CONTAINER) >/dev/null 2>&1 || true
	-docker network rm $(PG_TEST_NET) >/dev/null 2>&1 || true
