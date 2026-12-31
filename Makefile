# relay — dual-toolchain C build.
#   native gcc  : local dev / fast iterate (default)
#   Fil-C 0.686 : correctness gate (make verify-filc / make verify)
#   Zig 0.17.0  : release artifacts (make release)
CC ?= cc
AR ?= ar
CFLAGS ?= -O2 -g
CFLAGS += -std=gnu11 -Wall -Wextra -pthread -Iinclude -Isrc
LDLIBS := -pthread -lssl -lcrypto

B := build
OBJ := $(B)/obj
TOOLCHAIN := .tmp/toolchain
ZIG := $(TOOLCHAIN)/zig-x86_64-linux-0.17.0/zig
FILC := $(TOOLCHAIN)/filc-0.686-linux-x86_64/build/bin/clang

SRCS_COMMON := src/util.c src/feedback_ledger.c src/tls.c src/httpc.c src/otp.c \
               src/raft/raft_core.c src/raft/raft_store.c src/raft/raft_runtime.c \
               src/mailbox/mailbox.c src/mbproto/mbproto.c
OBJS_RAFT := $(OBJ)/raft_core.o $(OBJ)/raft_store.o $(OBJ)/raft_runtime.o
OBJS_SEC := $(OBJ)/tls.o $(OBJ)/httpc.o $(OBJ)/otp.o
OBJS_MAIL := $(OBJ)/mailbox.o
OBJS_PROTO := $(OBJ)/mbproto.o
OBJS_UTIL := $(OBJ)/util.o $(OBJ)/feedback_ledger.o

all: $(B)/libraft.a $(B)/libsec.a $(B)/libmailbox.a $(B)/libmbproto.a $(B)/libutil.a \
     $(B)/relayd $(B)/relay-ctl $(B)/dst_raft $(B)/otp_test

$(OBJ):
	mkdir -p $(OBJ)
$(OBJ)/%.o: src/% | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/util.o: src/util.c src/util.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/feedback_ledger.o: src/feedback_ledger.c include/feedback_ledger.h src/util.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/raft_core.o: src/raft/raft_core.c include/raft.h src/util.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/raft_store.o: src/raft/raft_store.c src/raft/raft_internal.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/raft_runtime.o: src/raft/raft_runtime.c include/raft.h src/raft/raft_internal.h include/tls.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/mailbox.o: src/mailbox/mailbox.c include/mailbox.h include/raft.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/mbproto.o: src/mbproto/mbproto.c include/mbproto.h include/httpc.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/tls.o: src/tls.c include/tls.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/httpc.o: src/httpc.c include/httpc.h include/tls.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/otp.o: src/otp.c include/otp.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/relayd.o: cmd/relayd.c include/mailbox.h include/raft.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@
$(OBJ)/relay_ctl.o: cmd/relay_ctl.c include/otp.h | $(OBJ)
	$(CC) $(CFLAGS) -c $< -o $@

$(B)/libraft.a: $(OBJS_RAFT)
	$(AR) rcs $@ $^
$(B)/libsec.a: $(OBJS_SEC)
	$(AR) rcs $@ $^
$(B)/libmailbox.a: $(OBJS_MAIL)
	$(AR) rcs $@ $^
$(B)/libmbproto.a: $(OBJS_PROTO)
	$(AR) rcs $@ $^
$(B)/libutil.a: $(OBJS_UTIL)
	$(AR) rcs $@ $^

LIBS = -L$(B) -lmailbox -lraft -lmbproto -lsec -lutil $(LDLIBS)
$(B)/relayd: $(OBJ)/relayd.o $(B)/libmailbox.a $(B)/libraft.a $(B)/libsec.a $(B)/libutil.a
	$(CC) $(CFLAGS) $< -o $@ $(LIBS)
$(B)/relay-ctl: $(OBJ)/relay_ctl.o $(B)/libsec.a $(B)/libutil.a
	$(CC) $(CFLAGS) $< -o $@ -L$(B) -lsec -lutil $(LDLIBS)
$(B)/dst_raft: tests/dst_raft.c $(B)/libraft.a $(B)/libutil.a
	$(CC) $(CFLAGS) $< -o $@ -L$(B) -lraft -lutil -pthread
$(B)/otp_test: tests/otp_test.c $(B)/libsec.a $(B)/libutil.a
	$(CC) $(CFLAGS) $< -o $@ -L$(B) -lsec -lutil $(LDLIBS)
$(B)/mailbox_model_test: tests/mailbox_model_test.c $(B)/libmailbox.a $(B)/libraft.a $(B)/libsec.a $(B)/libutil.a
	$(CC) $(CFLAGS) $< -o $@ $(LIBS)
$(B)/test_mailbox: tests/test_mailbox.c $(B)/libmbproto.a $(B)/libsec.a $(B)/libutil.a
	$(CC) $(CFLAGS) $< -o $@ -L$(B) -lmbproto -lsec -lutil $(LDLIBS)
$(B)/feedback_ledger_test: tests/feedback_ledger_test.c $(B)/libutil.a
	$(CC) $(CFLAGS) $< -o $@ -L$(B) -lutil $(LDLIBS)

DST_SEEDS ?= 64
DST_EVENTS ?= 5000
dst: $(B)/dst_raft
	./$(B)/dst_raft --seeds $(DST_SEEDS) --events $(DST_EVENTS)

test: all $(B)/test_mailbox $(B)/mailbox_model_test $(B)/feedback_ledger_test
	./$(B)/dst_raft --seeds $(DST_SEEDS) --events $(DST_EVENTS)
	./$(B)/otp_test
	./$(B)/mailbox_model_test
	./$(B)/feedback_ledger_test
	./tests/run_mailbox_test.sh

# ---- agent loop: Rust unit tests + end-to-end trace/timeout proof ----
test-agent:
	cd rs/relay-loop && cargo test --offline
	./tests/run_loop_trace_test.sh

# ---- toolchain (pinned downloads into .tmp/toolchain) ----
toolchain:
	./scripts/toolchain.sh fetch

# Egress resolution contract: environment proxy first, then the git proxy for
# github.com, then direct. Cheap, no build needed, runs before the fetch in CI.
toolchain-proxy-test:
	./tests/toolchain_proxy_test.sh

# ---- Fil-C validation gate: pure-C logic + DST under Fil-C 0.686 ----
# TLS transport uses OpenSSL (uninstrumented third-party lib), so the Fil-C gate
# covers raft core, DST, mailbox state machine/snapshot, OTP and protocol util;
# TLS/mTLS transport is exercised by native tests and the Zig release build.
FILC_FLAGS := -O2 -g -pthread -Iinclude -Isrc
FILC_BIN := $(B)/filc
# The pinned Fil-C clang needs glibc >= 2.34; fail with one clear line instead of
# a dynamic-loader dump when the gate runs on an older host.
.PHONY: filc-host-check
filc-host-check:
	./scripts/toolchain.sh filc-check

$(FILC_BIN)/dst_raft: tests/dst_raft.c src/raft/raft_core.c src/util.c | filc-host-check $(OBJ)
	mkdir -p $(FILC_BIN)
	$(FILC) $(FILC_FLAGS) tests/dst_raft.c src/raft/raft_core.c src/util.c -o $@
$(FILC_BIN)/otp_test: tests/otp_test.c src/otp.c src/util.c | filc-host-check $(OBJ)
	mkdir -p $(FILC_BIN)
	$(FILC) $(FILC_FLAGS) tests/otp_test.c src/otp.c src/util.c -o $@
$(FILC_BIN)/mailbox_model_test: tests/mailbox_model_test.c tests/filc_stubs.c src/mailbox/mailbox.c src/otp.c src/util.c src/raft/raft_core.c src/raft/raft_store.c src/raft/raft_runtime.c | filc-host-check $(OBJ)
	mkdir -p $(FILC_BIN)
	$(FILC) $(FILC_FLAGS) tests/mailbox_model_test.c tests/filc_stubs.c src/mailbox/mailbox.c src/otp.c src/util.c src/raft/raft_core.c src/raft/raft_store.c src/raft/raft_runtime.c -o $@

verify-filc: filc-host-check $(FILC_BIN)/dst_raft $(FILC_BIN)/otp_test $(FILC_BIN)/mailbox_model_test
	./$(FILC_BIN)/dst_raft --seeds $(DST_SEEDS) --events $(DST_EVENTS)
	./$(FILC_BIN)/otp_test
	./$(FILC_BIN)/mailbox_model_test
	@echo "Fil-C gate passed: DST + OTP + mailbox model (raft core, mailbox.c, otp.c, util.c)"

# ---- Zig/LLVM release build (pinned Zig 0.17.0, system glibc 2.36 + OpenSSL 3) ----
ZIG_CC := $(ZIG) cc -O2 -g -std=gnu11 -pthread -Iinclude -Isrc -idirafter /usr/include -idirafter /usr/include/x86_64-linux-gnu
ZIG_LINK := -L/usr/lib/x86_64-linux-gnu -lssl -lcrypto -lpthread
RELEASE_SRCS := src/util.c src/feedback_ledger.c src/tls.c src/httpc.c src/otp.c src/raft/raft_core.c src/raft/raft_store.c src/raft/raft_runtime.c src/mailbox/mailbox.c src/mbproto/mbproto.c
release: toolchain
	mkdir -p $(B)/zig
	$(ZIG_CC) $(RELEASE_SRCS) cmd/relayd.c -o $(B)/zig/relayd $(ZIG_LINK) -Wl,--export-dynamic
	$(ZIG_CC) src/otp.c src/util.c src/feedback_ledger.c cmd/relay_ctl.c -o $(B)/zig/relay-ctl $(ZIG_LINK)
	$(ZIG_CC) tests/dst_raft.c src/raft/raft_core.c src/util.c -o $(B)/zig/dst_raft -lpthread
	$(ZIG_CC) tests/otp_test.c src/otp.c src/util.c -o $(B)/zig/otp_test
	{ 	  echo "build_profile=release"; 	  echo "zig_version=$$($(ZIG) version)"; 	  echo "zig_sha256=$$(sha256sum $(ZIG) | cut -d' ' -f1)"; 	  echo "llvm_version=$$($(ZIG) cc --version | head -1)"; 	  echo "openssl_version=$$(openssl version)"; 	  echo "glibc=$$(ldd --version | head -1)"; 	  echo "source_commit=$$(git rev-parse HEAD 2>/dev/null || echo unknown)"; 	  sha256sum $(B)/zig/relayd $(B)/zig/relay-ctl $(B)/zig/dst_raft $(B)/zig/otp_test; 	} > $(B)/zig/MANIFEST.txt
	cat $(B)/zig/MANIFEST.txt

# ---- web: TypeScript sources in web/src, the built tree is web/dist ----
web-build:
	@test -d web/node_modules || (cd web && npm ci --no-audit --no-fund)
	cd web && npm run build

dev-gate:
	./scripts/dev-gate.sh --scope $(or $(SCOPE),all)

diag:
	python3 scripts/relay-diag.py

web-test:
	cd web && node --test test/*.test.mjs

# Build-drift gate: web/dist is committed, so a src change that is not rebuilt
# ships a UI that disagrees with the repository (master shipped a dist without
# lib/notify.js). Rebuild and fail on any diff.
web-build-check:
	@test -d web/node_modules || (cd web && npm ci --no-audit --no-fund)
	@cd web && npm run build && { test -z "$$(git status --porcelain -- dist)" || { git status --porcelain -- dist; git diff --stat -- dist; echo "web/dist does not match web/src: run 'make web-build' and commit web/dist."; exit 1; }; }

# Auto-UI lives in the submodule web/src/lib/auto-ui (github.com/DavidMusk93/auto-ui).
AUTO_UI_DIR ?= web/src/lib/auto-ui

auto-ui-build:
	cd $(AUTO_UI_DIR) && npm ci --no-audit --no-fund && npm run build

auto-ui-train:
	cd $(AUTO_UI_DIR) && npm ci --no-audit --no-fund && npm run train

auto-ui-check:
	cd web && npm run build && node src/lib/auto-ui/train/train.mjs --check --features dist/lib/auto-ui/auto-ui-features.js

auto-ui-harvest:
	cd web && npm run build && node auto-ui/harvest.mjs

todo-evolve:
	cd web && npm run build && node auto-ui/train-todo.mjs --with-feedback && npm run build && node --test test/todo.test.mjs

# ---- formal model gate (tla-ts) ----
TLA ?=
spec-check:
	@TLA_BIN="$(TLA)"; \
	if [ -z "$$TLA_BIN" ]; then TLA_BIN="$$(./scripts/toolchain.sh tla-fetch)"; fi; \
	count=0; \
	for spec in web/spec/*.ts; do \
	  echo "=== tla-ts: $$spec ==="; \
	  "$$TLA_BIN" "$$spec" || exit 1; \
	  count=$$((count + 1)); \
	done; \
	echo "spec-check passed: $$count tla-ts models, 0 errors"

# Mutation harness: re-introduce each defect the fix removed and require the
# spec to report the matching invariant violation (proves specs are not vacuous).
# Slower than spec-check, so it stays off the default CI path.
spec-mutate:
	@TLA_BIN="$(TLA)"; \
	if [ -z "$$TLA_BIN" ]; then TLA_BIN="$$(./scripts/toolchain.sh tla-fetch)"; fi; \
	TLA="$$TLA_BIN" python3 web/spec/mutate_notify_planner.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_notify_delivery.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_relay_loop_resilience.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_budget_tree.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_tier_escalation.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_branch_race.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_event_attention.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_slot_event_integrity.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_state_window_starvation.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_todo_self_evolution.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_event_freshness_read_gate.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_agent_dialogue.py && \
	TLA="$$TLA_BIN" python3 web/spec/mutate_operator_clarity_approvals.py

# ---- UI performance budget (needs python Playwright + Chromium) ----
perf-check:
	python3 scripts/perf/measure.py

# ---- parallel timing demo test (needs python Playwright + Chromium) ----
demo-check:
	python3 scripts/perf/demo_parallel.py

# ---- agent loop runtime identity: every relay-agent@* runs the on-disk binary ----
# Proves sha256(/proc/<pid>/exe) == sha256(ExecStart binary), start time is not
# older than that binary, and the capability marker is present. Needs the units,
# so it only runs on a relay host.
runtime-check:
	./deploy/verify-agent-runtime.sh

# ---- Markdown layout gate (Flowkit md-lint) ----
MD_LINT ?= md-lint
DOC_PATHS := README.md AGENTS.md docs examples
docs-check:
	@command -v $(MD_LINT) >/dev/null 2>&1 || { echo "md-lint not found (Flowkit md-lint required for docs gate)" >&2; exit 2; }
	$(MD_LINT) check $(DOC_PATHS)
	$(MD_LINT) format $(DOC_PATHS) --check
docs-format:
	@command -v $(MD_LINT) >/dev/null 2>&1 || { echo "md-lint not found" >&2; exit 2; }
	$(MD_LINT) format $(DOC_PATHS) --write

ci: test verify-filc release docs-check web-build-check spec-check

clean:
	rm -rf $(B)

.PHONY: all dst test test-agent web-build web-test web-build-check auto-ui-build auto-ui-train auto-ui-check spec-check spec-mutate perf-check demo-check toolchain verify-filc release docs-check docs-format runtime-check dev-gate diag ci clean
