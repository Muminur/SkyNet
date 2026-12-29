# SkyNet: one-word entry points. Everything stays inside this folder (.venv, app/build).
PY := .venv/bin/python
CLI := $(PY) -m skynet.cli

.PHONY: app app-debug app-stable brain-only open brain doctor demo dmg dmg-check test test-python test-swift clean help

help:
	@echo "make app         Python brain + SkyNet.app in one go (scripts/install.sh)"
	@echo "make app-debug   same, with a faster debug build of the app"
	@echo "make app-stable  same, signed with a local identity so rebuilds keep macOS permissions"
	@echo "make open        open app/build/SkyNet.app"
	@echo "make doctor      check permissions, keys and models, with fixes in plain words"
	@echo "make demo        safe dry run in the terminal with the scripted demo model (no key)"
	@echo "make brain       run the brain on ws://127.0.0.1:8765 (the app starts one by itself)"
	@echo "make dmg         dist/SkyNet.dmg with the brain inside (scripts/build_dmg.sh)"
	@echo "make dmg-check   mount it and prove the app runs its bundled brain (scripts/check_dmg.sh)"
	@echo "make bench-speed end of speech to feedback, first action and written answer, offline (scripts/bench_speed.py)"
	@echo "make bench-report  BENCHMARKS.md from the raw runs in benchmarks/ (scripts/bench_report.py)"
	@echo "make test        Python tests and Swift tests"
	@echo "make test-all    brain, macOS, Windows and Linux clients, protocol (clients/MONOREPO.md)"
	@echo "make check-windows  type-check the real Windows backends from any OS (rustup target add x86_64-pc-windows-msvc)"
	@echo "make check-linux type-check the Linux client for x86_64 Linux from any OS (rustup target)"
	@echo "make lint-linux  Linux only: clippy on the Linux client with Wayland capture (needs libpipewire and clang)"
	@echo "make ci          the merge gate: lint, schema, tests with coverage, Rust, Swift, security (what CI runs)"
	@echo "make fmt         format Python (ruff) and Rust (cargo fmt), and apply safe lint fixes"
	@echo "make clean       remove .venv and build output"

app:
	scripts/install.sh

app-debug:
	scripts/install.sh --debug

app-stable:
	SKYNET_LOCAL_SIGN=1 scripts/install.sh

brain-only:
	scripts/install.sh --brain

open:
	open app/build/SkyNet.app

$(PY):
	scripts/install.sh --brain

brain: $(PY)
	$(CLI) serve

doctor: $(PY)
	$(CLI) doctor

demo: $(PY)
	$(CLI) run --provider fake:demo --decider local --text "show me a dry run"

dmg:
	scripts/build_dmg.sh

dmg-check:
	scripts/check_dmg.sh

test: test-python test-swift

test-python: $(PY)
	$(PY) -m pip install --quiet --disable-pip-version-check -e '.[dev]' 2>/dev/null || uv pip install --quiet --python $(PY) -e '.[dev]'
	$(PY) -m pytest -p no:cacheprovider

test-swift:
	app/scripts/test.sh

clean:
	rm -rf .venv app/build app/.build build/dmg dist

# ---------------------------------------------------------------- monorepo parts (clients/MONOREPO.md)
# These targets never write the installed app's brain path: `make venv` builds
# .venv for tests only.
CLIENTS := clients/Cargo.toml

.PHONY: venv test-all test-brain test-protocol test-gate-parity test-lines-parity test-clients test-windows check-windows test-linux test-macos build-clients check-linux lint-linux e2e-linux e2e-wayland appimage-linux

# The Windows backends type-check from any OS: `rustup target add
# x86_64-pc-windows-msvc` for the pinned toolchain first (no linker needed).
RUST_TOOLCHAIN := 1.98.1
WINDOWS_TARGET := x86_64-pc-windows-msvc

# The Linux client's real backends compile only for Linux. check-linux
# type-checks them for x86_64 Linux from macOS or Windows with the pinned
# toolchain from rustup (no linker, no C libraries). The pipewire feature
# needs libpipewire, so it is built on Linux only (e2e-wayland, appimage-linux).
RUSTUP ?= $(shell command -v rustup 2>/dev/null || echo /opt/homebrew/opt/rustup/bin/rustup)
LINUX_TARGET := x86_64-unknown-linux-gnu

venv:
	@if [ ! -x $(PY) ]; then if command -v uv >/dev/null 2>&1; then uv venv --quiet --python ">=3.11" .venv; else python3 -m venv .venv; fi; fi
	@if command -v uv >/dev/null 2>&1; then uv pip install --quiet --python $(PY) -e '.[dev]'; else $(PY) -m pip install --quiet --disable-pip-version-check -e '.[dev]'; fi

test-all: test-brain test-macos test-clients

test-brain: venv
	$(PY) -m pytest -p no:cacheprovider

test-protocol: venv
	$(PY) -m pytest -p no:cacheprovider tests/test_protocol_spec.py
	app/scripts/test.sh --filter ProtocolSpecTests
	cargo test --locked --manifest-path $(CLIENTS) -p skynet-client-core --test spec
	cargo test --locked --manifest-path $(CLIENTS) -p skynet-protocol --test spec

# The Rust brain's safety gate against the Python gate's verdicts
# (the Rust brain plan, phase 1): the fixture still matches the Python gate,
# and the Rust gate gives the same verdict on every case.
# Changing the Python gate: regenerate the fixture, run this, and add each
# case it prints where Python is now stricter to
# clients/brain/gate/tests/pending_rust.json with your PR number. Safety
# fixes land in Python first; the entries go when Rust is ported.
test-gate-parity: venv
	$(PY) -m pytest -p no:cacheprovider tests/test_gate_parity_fixture.py
	cargo test --locked --manifest-path $(CLIENTS) -p skynet-gate
	cargo test --locked --release --manifest-path $(CLIENTS) -p skynet-gate --test backtracking

# The Rust brain's line parser against the Python parser, the same way.
test-lines-parity: venv
	$(PY) -m pytest -p no:cacheprovider tests/test_lines_parity_fixture.py
	cargo test --locked --manifest-path $(CLIENTS) -p skynet-pycompat -p skynet-lines

test-clients: venv
	SKYNET_PYTHON=$(abspath $(PY)) cargo test --locked --manifest-path $(CLIENTS)

test-windows:
	cargo test --locked --manifest-path $(CLIENTS) -p skynet-windows

# The toolchain's own cargo and rustc, so a Homebrew Rust earlier on PATH is not used.
check-windows:
	RUSTFLAGS="-D warnings" RUSTC="$$(rustup which --toolchain $(RUST_TOOLCHAIN) rustc)" \
		"$$(rustup which --toolchain $(RUST_TOOLCHAIN) cargo)" check --locked --manifest-path $(CLIENTS) \
		--workspace --all-targets --target $(WINDOWS_TARGET)

# The Linux client and the core it runs on, with the core's end-to-end tests
# against the real brain.
test-linux: venv
	SKYNET_PYTHON=$(abspath $(PY)) cargo test --locked --manifest-path $(CLIENTS) -p skynet-linux -p skynet-client-core

check-linux:
	$(RUSTUP) toolchain install $(RUST_TOOLCHAIN) --profile minimal --target $(LINUX_TARGET) --no-self-update
	RUSTC="$$($(RUSTUP) which rustc --toolchain $(RUST_TOOLCHAIN))" CARGO_TARGET_DIR=clients/target/linux-check \
		"$$($(RUSTUP) which cargo --toolchain $(RUST_TOOLCHAIN))" check --locked --manifest-path $(CLIENTS) \
		-p skynet-linux -p skynet-client-core --target $(LINUX_TARGET) --tests

# Linux only: needs libpipewire-0.3-dev and clang for the pipewire feature.
lint-linux:
	$(RUSTUP) toolchain install $(RUST_TOOLCHAIN) --profile minimal --component clippy --no-self-update
	$(CARGO) clippy --locked --manifest-path $(CLIENTS) -p skynet-linux -p skynet-client-core \
		--features skynet-linux/pipewire --all-targets -- -D warnings

# Linux only: Xvfb, at-spi2-core and the GTK fixture (clients/linux/scripts/e2e.sh).
e2e-linux: venv
	SKYNET_PYTHON=$(abspath $(PY)) clients/linux/scripts/e2e.sh

# Linux only: a headless Mutter, the desktop portal and PipeWire (clients/linux/scripts/e2e-wayland.sh).
e2e-wayland: venv
	SKYNET_PYTHON=$(abspath $(PY)) clients/linux/scripts/e2e-wayland.sh

# Linux x86_64 only: builds .scratch/appimage/SkyNet-x86_64.AppImage. Never publishes.
appimage-linux:
	clients/linux/packaging/build-appimage.sh

test-macos:
	app/scripts/test.sh

build-clients:
	cargo build --locked --release --manifest-path $(CLIENTS)

# ---------------------------------------------------------------- CI gate (CONTRIBUTING.md: The merge gate)
# `make ci` runs what CI runs, in this order, and stops at the first problem.
# Each CI job runs one of the ci-* targets below (Windows jobs run the same
# pytest and cargo commands directly, since this Makefile uses .venv/bin).
# Tools are pinned and checksum-verified into .tools/ by scripts/ci/tools.sh;
# Rust comes from rustup's pinned toolchain, never a Homebrew cargo on PATH.
TOOLS_BIN := .tools/bin
TPY := .tools/venv/bin
# The pinned toolchain's own folder first on PATH, so cargo, rustc, clippy and
# rustfmt all come from it (a Homebrew Rust on PATH has no Windows std).
TOOLCHAIN_BIN = $(dir $(shell rustup which --toolchain $(RUST_TOOLCHAIN) cargo))
CARGO = PATH="$(TOOLCHAIN_BIN):$$PATH" cargo
# Line coverage of the brain on macOS was 81.11% on 15 Dec 2026; the floor
# sits one point under it. Raise it when coverage goes up, never lower it.
# The same floor holds on Linux, where CI runs: the suite covered 87.64% on
# Windows on 21 Dec 2026, which like Linux cannot run the macOS-only modules.
COV_FAIL_UNDER := 80.11
# Own temp folder: the shared system one is cleaned up by other pytest runs on
# the same machine, which fails tests at setup.
PYTEST_ARGS := -p no:cacheprovider --basetemp .scratch/pytest-tmp
# These scans only use the standard library. Prefer an existing project
# interpreter, or the Python 3.11+ selected by the standalone CI job.
GATE_PY = $(firstword $(wildcard $(PY)) $(wildcard $(TPY)/python) python3)
LEAK_SCAN = $(GATE_PY) scripts/ci/gate.py leaks

.PHONY: ci tools fmt ci-lint ci-style ci-types ci-schema ci-generated ci-python ci-rust ci-swift ci-swift-lint ci-security ci-secrets ci-deps ci-workflows ci-leaks ci-conflicts

ci: ci-lint ci-schema ci-generated ci-python ci-rust ci-swift ci-security
	@echo "make ci: PASS"

CI_TOOLS := tools-python tools-gitleaks tools-actionlint tools-cargo-deny
.PHONY: $(CI_TOOLS)
tools: $(CI_TOOLS)

$(CI_TOOLS):
	@scripts/ci/tools.sh $(@:tools-%=%)

fmt: tools-python
	$(TPY)/ruff check --fix .
	$(TPY)/ruff format .
	$(CARGO) fmt --manifest-path $(CLIENTS) --all

# Lint: ruff (rules in pyproject.toml), ruff format, cargo fmt; mypy with a ceiling.
ci-lint: ci-style ci-types

ci-style: tools-python venv
	$(TPY)/ruff check .
	$(TPY)/ruff format --check .
	$(CARGO) fmt --manifest-path $(CLIENTS) --all --check

# mypy found this many errors in src/ on 21 Dec 2026. More fails the gate:
# lower it when errors are fixed, never raise it. One platform for every
# machine, so the count does not depend on who runs it.
MYPY_CEILING := 125
ci-types: tools-python venv
	@mkdir -p .scratch
	@$(TPY)/mypy --platform linux --python-executable $(PY) > .scratch/mypy.txt 2>&1 || true
	@grep -E '^(Found|Success)' .scratch/mypy.txt || { cat .scratch/mypy.txt; echo "mypy did not finish"; exit 1; }
	@n=$$(grep -c ': error:' .scratch/mypy.txt || true); \
		if [ "$$n" -gt $(MYPY_CEILING) ]; then grep ': error:' .scratch/mypy.txt; \
			echo "mypy: $$n errors in src/, at most $(MYPY_CEILING) allowed"; exit 1; fi; \
		echo "mypy: $$n error(s) in src/, at most $(MYPY_CEILING) allowed"

# The protocol schema is valid JSON Schema and every example in it validates,
# and the brain's frames match it (tests/test_protocol_spec.py).
ci-schema: venv
	@mkdir -p .scratch  # --basetemp's parent: a fresh checkout has no .scratch yet
	$(PY) -m pytest $(PYTEST_ARGS) tests/test_protocol_spec.py

# What gen_fixtures.py writes for the Rust brain (its prompt texts and the
# parity fixture) is what the Python code gives now. Writes nothing.
ci-generated: venv
	$(PY) clients/brain/server/tests/fixtures/gen_fixtures.py --check

ci-python: venv
	@mkdir -p .scratch/coverage  # also --basetemp's parent (.scratch)
	$(PY) -m coverage run -m pytest $(PYTEST_ARGS)
	@echo "line coverage (%), floor $(COV_FAIL_UNDER):"
	$(PY) -m coverage report --format=total --fail-under=$(COV_FAIL_UNDER)

# Clippy with warnings as errors (also for the Windows backends from macOS and
# Linux), then every client test, end to end against the real brain.
ci-rust: venv
	$(CARGO) clippy --locked --manifest-path $(CLIENTS) --workspace --all-targets -- -D warnings
	@if ! rustup target list --toolchain $(RUST_TOOLCHAIN) --installed | grep -qx $(WINDOWS_TARGET); then \
		echo "missing: rustup target add $(WINDOWS_TARGET) --toolchain $(RUST_TOOLCHAIN)"; exit 1; fi
	$(CARGO) clippy --locked --manifest-path $(CLIENTS) --workspace --all-targets --target $(WINDOWS_TARGET) -- -D warnings
	SKYNET_PYTHON=$(abspath $(PY)) $(CARGO) test --locked --manifest-path $(CLIENTS)
	# The deny patterns' timing guard (debug builds skip it).
	$(CARGO) test --locked --release --manifest-path $(CLIENTS) -p skynet-gate --test backtracking

# A bare @State attribute fails to build with the macOS 27 SDK under Command
# Line Tools (it is a macro there whose plugin ships only with Xcode, #386).
# Views use @ViewState (app/Sources/*/ViewState.swift) instead. Catches
# @State, @SwiftUI.State and @State<...>; comment lines are skipped.
ci-swift-lint:
	@if grep -rnE '@(SwiftUI\.)?State([^A-Za-z0-9_]|$$)' app/Sources app/Tests | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//'; then \
		echo "bare @State found: use @ViewState instead (#386)"; exit 1; fi

ci-swift: ci-swift-lint
	@if [ "$$(uname -s)" = Darwin ]; then \
		swift build --package-path app && app/scripts/test.sh; \
	else echo "swift: macOS only, skipped on $$(uname -s)"; fi

ci-security: ci-secrets ci-deps ci-workflows ci-leaks ci-conflicts

# Secrets anywhere in the git history (.gitleaks.toml lets through the made-up keys in tests).
ci-secrets: tools-gitleaks
	$(TOOLS_BIN)/gitleaks detect --source . --no-banner --redact --exit-code 1

# Known vulnerabilities: every exact Python pin (pyproject.toml, all platforms
# and extras), the DMG's and the AppImage's hashed brain locks, the CI tools'
# lock; then RustSec
# advisories, licenses and sources (crates.io only) with cargo-deny.
#
# Each ignore names one advisory and why; any other advisory fails the gate.
# GHSA-rr9w-vmjp-9cg9 (CVE-2026-137940): a crash in Pillow's ImageMath integer
# divide/modulo, which SkyNet does not call. No patched Pillow exists as of
# 2026-12-22 (13.0.0 is the latest and is affected). Once a fixed release is
# out, remove this ignore and bump the pin (pyproject.toml, and the brain
# locks with scripts/dmg_brain.py lock).
PIP_AUDIT_IGNORES := --ignore-vuln GHSA-rr9w-vmjp-9cg9
# cargo-deny checks the whole workspace once for each of these targets. One run
# with all of them would mix them up: it keeps a crate that is Linux only below
# one that is Windows only, which no build contains (clients/deny.toml).
# Each is target=features=crate: the features its release is built with
# (build-msi.ps1 -Speech, build-appimage.sh) and a crate that only they bring,
# which the run must then have. Not --all-features: no Linux build has ONNX
# Runtime (ort).
DENY_TARGETS := $(WINDOWS_TARGET)=skynet-brain/onnx=ort aarch64-apple-darwin== \
	$(LINUX_TARGET)=skynet-linux/pipewire=pipewire
ci-deps: tools-python tools-cargo-deny
	$(TPY)/python scripts/ci/gate.py pins --out .scratch/ci/pins.txt
	$(TPY)/pip-audit --strict --progress-spinner off $(PIP_AUDIT_IGNORES) --no-deps --disable-pip -r .scratch/ci/pins.txt
	$(TPY)/pip-audit --strict --progress-spinner off $(PIP_AUDIT_IGNORES) --require-hashes --disable-pip -r scripts/brain-lock.txt
	$(TPY)/pip-audit --strict --progress-spinner off $(PIP_AUDIT_IGNORES) --require-hashes --disable-pip -r scripts/brain-lock-linux.txt
	$(TPY)/pip-audit --strict --progress-spinner off --require-hashes --disable-pip -r scripts/ci/requirements-tools.txt
	@PATH="$(TOOLCHAIN_BIN):$$PATH"; export PATH; \
	for entry in $(DENY_TARGETS); do \
		target=$${entry%%=*}; crate=$${entry##*=}; features=$${entry#*=}; features=$${features%=*}; \
		echo "cargo-deny for $$target, features: $${features:-default}"; \
		set -- --manifest-path $(CLIENTS) --locked --target $$target $${features:+--features $$features}; \
		if [ -n "$$crate" ]; then \
			$(TOOLS_BIN)/cargo-deny --color never "$$@" list --layout crate | grep -E "^($$crate|$$crate-sys|libspa|libspa-sys)@" \
				|| { echo "$$crate is not in the run for $$target" >&2; exit 1; }; \
		fi; \
		$(TOOLS_BIN)/cargo-deny "$$@" check || exit 1; \
	done

# Workflows: actionlint, zizmor, and our policy (no pull_request_target,
# actions pinned by commit, read-only token by default, a timeout on every
# job, no continue-on-error).
ci-workflows: tools-python tools-actionlint
	@sh scripts/ci/test_tools.sh
	$(TOOLS_BIN)/actionlint
	$(TPY)/zizmor --no-progress --min-severity low .github
	$(TPY)/python scripts/ci/gate.py workflows

ci-leaks:
	$(LEAK_SCAN)

# Merge conflict markers in any tracked text file, docs/ included (stdlib only).
ci-conflicts:
	$(GATE_PY) scripts/ci/gate.py conflicts

# End of speech to feedback, first action and first written answer, offline:
# fake model, fixture audio, a simulated FixtureApp, fixed seed.
# ARGS="--runs 5 --scenario search" for a quick look, ARGS="--replay" for the endpoint only.
.PHONY: bench-speed
bench-speed: venv
	$(PY) scripts/bench_speed.py $(ARGS)

# BENCHMARKS.md, rendered from the raw runs in benchmarks/ (never edit it by hand).
.PHONY: bench-report
bench-report: venv
	$(PY) scripts/bench_report.py

