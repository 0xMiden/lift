COMPOSE ?= $(shell if docker compose version >/dev/null 2>&1; then echo 'docker compose'; else echo 'docker-compose'; fi)
.DEFAULT_GOAL := up
LIFT_DIR ?= .drex/lift
LIFT_RPC_PORT ?= 57393
ROLE_PROJECT ?= lift-roles
ROLE_DIR ?= .drex/roles
ROLE_RPC_PORT ?= 57394
export CREDIT_WEB_PORT ?= 3110
COMPAT_REF ?= 8407ab1206436c2787ef5aa744f01803f3fd74a2
TOKEN = $(LIFT_DIR)/operator.token
ROLE_TOKEN = $(ROLE_DIR)/operator.token
NETWORK = LIFT_OPERATOR_TOKEN="$$(cat "$(TOKEN)")" LIFT_RPC_PORT="$(LIFT_RPC_PORT)" $(COMPOSE) --profile explorer --profile note-transport
ROLE_ENV = LIFT_OPERATOR_TOKEN="$$(cat "$(ROLE_TOKEN)")" LIFT_RPC_PORT="$(ROLE_RPC_PORT)"
ROLE_COMPOSE = $(COMPOSE) --project-name "$(ROLE_PROJECT)" -f compose.yaml -f compose.override.yaml -f compose.roles.yaml
ROLE_NETWORK = $(ROLE_ENV) $(ROLE_COMPOSE)
ROLE_EXPLORER = $(ROLE_NETWORK) --profile explorer
PARTICIPANTS = fidc scd borrower
ROLE_BOOTSTRAP = $(addprefix bootstrap-,$(PARTICIPANTS))
SERVICES = ntx-builder

.PHONY: up ccb-up demo ccb-demo network-demo down ccb-down status setup accounts roles-up roles-status roles-check roles-messages-check roles-settlement-check roles-authority-check roles-compat-check roles-recovery-check roles-upgrade-check roles-down credit-e2e

$(sort $(TOKEN) $(ROLE_TOKEN)):
	@umask 077 && mkdir -p "$(@D)" && openssl rand -hex 32 > "$@"

network-demo: SERVICES =
network-demo: BUILD_EXPLORER = --build
up ccb-up network-demo: $(TOKEN)
	@$(NETWORK) up --detach --wait --wait-timeout 420 $(BUILD_EXPLORER) $(SERVICES)

demo:
	@./scripts/credit-v2 -j1 credit-roles-up credit-web-up

ccb-demo: roles-up
	@$(MAKE) roles-settlement-check

setup: $(TOKEN)
	@set -eu; umask 077; \
		funding_file=$$(mktemp); \
		trap 'rm -f "$$funding_file"' EXIT; \
		$(NETWORK) exec -T sequencer cat /data/usdcx/distributor.genesis.mac > "$$funding_file"; \
		cargo run --release --locked -p drex-ccb-runner --bin drex-ccb-local -- setup \
			--rpc "http://127.0.0.1:$(LIFT_RPC_PORT)" --accounts "$(LIFT_DIR)/accounts" \
			--funding-account "$$funding_file"

accounts:
	@cat "$(LIFT_DIR)/accounts/accounts.tsv"

status: $(TOKEN)
	@$(NETWORK) ps --all

roles-up: $(ROLE_TOKEN)
	@$(ROLE_NETWORK) --parallel 1 build $(PARTICIPANTS) bootstrap-fidc provision-roles relayer launcher e2e authority-audit
	@$(ROLE_NETWORK) up --detach --wait --wait-timeout 420 ntx-builder relayer
	@$(ROLE_NETWORK) stop $(PARTICIPANTS) $(ROLE_BOOTSTRAP)
	@$(ROLE_NETWORK) up --detach --no-deps --no-build $(ROLE_BOOTSTRAP)
	@$(ROLE_NETWORK) run --rm --no-deps -T provision-roles
	@set -e; for service in $(ROLE_BOOTSTRAP); do \
		id=$$($(ROLE_NETWORK) ps --all --quiet "$$service"); \
		test "$$(docker wait "$$id")" = 0; \
	done
	@$(ROLE_NETWORK) up --detach --no-deps --wait --wait-timeout 420 $(PARTICIPANTS)
	@$(MAKE) roles-status

roles-status: $(ROLE_TOKEN)
	@$(ROLE_NETWORK) ps $(PARTICIPANTS) relayer
	@$(ROLE_NETWORK) run --rm --no-deps -T launcher

roles-check: $(ROLE_TOKEN)
	@$(ROLE_ENV) sh verification/roles/check-isolation.sh $(ROLE_COMPOSE)

roles-messages-check: $(ROLE_TOKEN)
	@$(ROLE_ENV) bash verification/roles/check-messages.sh $(ROLE_COMPOSE)

roles-settlement-check: $(ROLE_TOKEN)
	@$(ROLE_ENV) bash verification/roles/check-settlement.sh $(ROLE_COMPOSE)

roles-authority-check: $(ROLE_TOKEN)
	@$(ROLE_ENV) python3 verification/roles/check-authority.py $(ROLE_COMPOSE)

roles-compat-check:
	@bash verification/roles/check-compatibility.sh "$(COMPAT_REF)"

roles-recovery-check: $(ROLE_TOKEN)
	@cargo build --release --locked -p drex-atomic-ccb-verification --example rpc-fault-proxy
	@cargo build --release --locked -p drex-ccb-runner --bin drex-network-status
	@$(ROLE_ENV) python3 verification/roles/check-resilience.py recovery $(ROLE_COMPOSE)

roles-upgrade-check: $(ROLE_TOKEN)
	@cargo build --release --locked -p drex-ccb-runner --bin drex-network-status
	@$(ROLE_ENV) COMPAT_REF="$(COMPAT_REF)" python3 verification/roles/check-resilience.py upgrade $(ROLE_COMPOSE)

# CREDIT_SCENARIO selects bond, escrow-reclaim, confiscation, tracking, bond-tracking, collateral, pool or all.
credit-e2e: $(ROLE_TOKEN)
	@$(ROLE_NETWORK) build credit-e2e
	@$(ROLE_NETWORK) up --detach --wait --wait-timeout 420 ntx-builder
	@$(ROLE_NETWORK) run --rm --no-deps -T credit-e2e

roles-down: $(ROLE_TOKEN)
	@$(ROLE_EXPLORER) down

down ccb-down: $(TOKEN)
	@$(NETWORK) down

# Remove the retired observer containers when upgrading an existing role project.
define RETIRE_CREDIT_OBSERVER
	@set -e; for service in credit-observer-web credit-observer; do \
		ids=$$(docker ps -aq --filter "label=com.docker.compose.project=$(ROLE_PROJECT)" --filter "label=com.docker.compose.service=$$service"); \
		if test -n "$$ids"; then docker rm -f $$ids >/dev/null; fi; \
	done
endef

.PHONY: roles-midenscan-up frontends-up frontends-down demo-loan credit-web-up credit-web-down
# Behind the public front door, Midenscan's frontend and API run with the overlay's settings
# and without the loopback router. Starting them from here would undo that, so while the front
# door is up only the node and the indexer are brought up to date.
CREDIT_FRONT_DOOR = docker ps -q --filter "label=com.docker.compose.project=$(ROLE_PROJECT)" --filter "label=com.docker.compose.service=credit-caddy"
roles-midenscan-up: $(ROLE_TOKEN)
	@if test -n "$$($(CREDIT_FRONT_DOOR))"; then \
		$(ROLE_EXPLORER) up --detach --wait --wait-timeout 420 --build ntx-builder explorer-indexer; \
		echo "Midenscan is serving the public desks. Run credit-public-up for this Compose project to restart its frontend and API."; \
	else \
		$(ROLE_EXPLORER) up --detach --wait --wait-timeout 420 --build ntx-builder explorer-indexer explorer-frontend; \
	fi
	$(RETIRE_CREDIT_OBSERVER)
	@if test -z "$$($(CREDIT_FRONT_DOOR))"; then $(ROLE_EXPLORER) up --detach --wait router; fi

frontends-up: roles-midenscan-up
	@$(ROLE_ENV) bash frontends/start.sh $(ROLE_COMPOSE)

frontends-down: $(ROLE_TOKEN)
	@$(ROLE_NETWORK) -f frontends/compose.yaml rm --stop --force scd-web fidc-web debtor-web ccb-web brl-web ccb-issuer brl-issuer

demo-loan: $(ROLE_TOKEN)
	@$(ROLE_NETWORK) -f frontends/compose.yaml run --rm --no-deps -T --entrypoint drex-provision-roles provision-roles \
		demo-agreements --register /var/lib/lift/bootstrap/web-loan --rpc "$${LIFT_RPC_URL:-http://sequencer:57291}" \
		--enrollments /var/lib/lift/enrollment --borrower-base-units 1000000000

# The credit flow as a web demo on http://127.0.0.1:3110, one page per role.
CREDIT_WEB = $(ROLE_NETWORK) -f frontends/compose.yaml
credit-web-up: roles-midenscan-up
	@$(CREDIT_WEB) --parallel 1 build credit-api credit-web
	@$(CREDIT_WEB) up --detach --no-build --no-deps --wait --wait-timeout 120 credit-api
	@$(CREDIT_WEB) up --detach --no-build --no-deps credit-web

credit-web-down: $(ROLE_TOKEN)
	@$(CREDIT_WEB) rm --stop --force credit-web credit-api

# The credit demo with one backend and one desk per role.
CREDIT_PARTIES = originator creditor investor borrower authority holder recovery
# The lending pool has a backend and a desk and no bootstrap: it is an account without a key,
# which the provisioner deploys and the issuer's bootstrap funds.
CREDIT_BACKENDS = $(addprefix credit-,$(CREDIT_PARTIES) pool)
CREDIT_BOOTSTRAP = $(addprefix credit-bootstrap-,$(CREDIT_PARTIES))
CREDIT_ROLES = $(ROLE_NETWORK) -f compose.credit-roles.yaml
.PHONY: credit-roles-up credit-roles-claim credit-roles-check credit-roles-verify credit-roles-down credit-roles-reset
credit-roles-up: roles-midenscan-up
	@$(CREDIT_ROLES) --parallel 1 build credit-originator credit-originator-web
	@# A running backend holds its wallet's store, which its bootstrap opens too. On an update
	@# the backends stop here and start again below with the new image.
	@$(CREDIT_ROLES) stop $(CREDIT_BACKENDS)
	@$(CREDIT_ROLES) up --detach --no-deps --no-build $(CREDIT_BOOTSTRAP)
	@$(CREDIT_ROLES) run --rm --no-deps -T credit-provision
	@set -e; for service in $(CREDIT_BOOTSTRAP); do \
		id=$$($(CREDIT_ROLES) ps --all --quiet "$$service"); \
		test "$$(docker wait "$$id")" = 0; \
	done
	@$(CREDIT_ROLES) up --detach --no-deps --no-build --wait --wait-timeout 420 $(CREDIT_BACKENDS)
	@$(CREDIT_ROLES) up --detach --no-deps --no-build $(addsuffix -web,$(CREDIT_BACKENDS))
	@$(CREDIT_ROLES) ps $(CREDIT_BACKENDS)

# The issuer mints the starting balances at enrolment. Each account holder claims its own:
# at its desk, or here, where each backend is asked from inside its own container.
credit-roles-claim: $(ROLE_TOKEN)
	@$(ROLE_ENV) sh verification/credit-roles/claim-starting.sh $(ROLE_COMPOSE) -f compose.credit-roles.yaml

credit-roles-check: $(ROLE_TOKEN)
	@$(ROLE_ENV) sh verification/credit-roles/check-isolation.sh $(ROLE_COMPOSE) -f compose.credit-roles.yaml

credit-roles-verify: $(ROLE_TOKEN)
	@$(ROLE_ENV) bash verification/credit-roles/drive.sh $(ROLE_COMPOSE) -f compose.credit-roles.yaml

.PHONY: credit-browser-walks
credit-browser-walks: CREDIT_WALK_DIR ?= $(abspath $(ROLE_DIR))/browser-walks
credit-browser-walks:
	@umask 077 && mkdir -p "$(CREDIT_WALK_DIR)/shared" "$(CREDIT_WALK_DIR)/roles"
	node verification/credit-web/ui.mjs "http://localhost:$(CREDIT_WEB_PORT)" "$(CREDIT_WALK_DIR)/shared"
	node verification/credit-roles/business.mjs "http://localhost:$(CREDIT_WEB_PORT)" "$(CREDIT_WALK_DIR)/shared" single
	node verification/credit-roles/ui.mjs http://localhost "$(CREDIT_WALK_DIR)/roles"
	node verification/credit-roles/business.mjs http://localhost "$(CREDIT_WALK_DIR)/roles"

credit-roles-down: $(ROLE_TOKEN)
	$(RETIRE_CREDIT_OBSERVER)
	@$(CREDIT_ROLES) rm --stop --force $(addsuffix -web,$(CREDIT_BACKENDS)) $(CREDIT_BACKENDS) $(CREDIT_BOOTSTRAP)

# Discard every role's wallet, keys and state, and nothing else: the chain and the other
# services of the project stay. `credit-roles-up` then enrols a fresh set of roles.
CREDIT_VOLUMES = $(foreach role,$(CREDIT_PARTIES) pool,$(addprefix $(ROLE_PROJECT)_credit-$(role)-,state token enrollment)) $(ROLE_PROJECT)_credit-provision-state
# The volumes of the retired network desk's observer, so that an update leaves none behind.
CREDIT_RETIRED_VOLUMES = $(addprefix $(ROLE_PROJECT)_credit-observer-,state token enrollment seat)
credit-roles-reset: credit-roles-down
	@docker volume rm --force $(CREDIT_VOLUMES) $(CREDIT_RETIRED_VOLUMES)

# The desks on the internet behind Caddy, with a sign-in and one seat per desk. Needs
# CREDIT_PUBLIC_DOMAIN and CREDIT_DESK_ENV_FILE (see compose.credit-public.yaml). The roles
# must be up. CREDIT_PUBLIC_SERVICES limits what is (re)started, for example to the desks.
CREDIT_DESKS = $(addsuffix -web,$(CREDIT_BACKENDS))
CREDIT_PUBLIC = $(CREDIT_ROLES) -f compose.credit-public.yaml --profile explorer
CREDIT_PUBLIC_SERVICES ?= $(CREDIT_DESKS) credit-caddy
.PHONY: credit-public-up credit-public-check credit-public-down
# Midenscan gets a password of its own, CREDIT_EXPLORER_PASSWORD, from the environment. It must
# not be a desk's password. It reaches Caddy as an Argon2id hash, and the two containers that
# look at it on their standard input, never as an argument.
credit-public-up: $(ROLE_TOKEN)
	@set -eu; \
		test -n "$${CREDIT_EXPLORER_PASSWORD:-}" || { echo "set CREDIT_EXPLORER_PASSWORD, the password of the user viewer at Midenscan" >&2; exit 1; }; \
		export CREDIT_EXPLORER_AUTH_HASH=unset; \
		printf '%s\n' "$$CREDIT_EXPLORER_PASSWORD" | $(CREDIT_PUBLIC) run --rm --no-deps -T --entrypoint sh credit-originator-web \
			-ec 'read -r explorer; test -n "$$CREDIT_DESK_PASSWORD"; if [ "$$explorer" = "$$CREDIT_DESK_PASSWORD" ] || [ "$$explorer" = "$$CREDIT_PRESENTER_PASSWORD" ]; then echo "CREDIT_EXPLORER_PASSWORD must differ from the desk and presenter passwords" >&2; exit 1; fi'; \
		hash=$$(printf '%s\n' "$$CREDIT_EXPLORER_PASSWORD" | $(CREDIT_PUBLIC) run --rm --no-deps -T \
			--entrypoint caddy credit-caddy hash-password --algorithm argon2id); \
		test -n "$$hash"; \
		export CREDIT_EXPLORER_AUTH_HASH="$$hash"; \
		$(CREDIT_PUBLIC) up --detach --no-deps --no-build --wait explorer-backend explorer-frontend; \
		$(CREDIT_PUBLIC) up --detach --no-deps --no-build $(CREDIT_PUBLIC_SERVICES)
	@$(ROLE_EXPLORER) stop router

# The check only looks at running containers, so the hash Caddy was started with is not needed.
credit-public-check: $(ROLE_TOKEN)
	@$(ROLE_ENV) CREDIT_EXPLORER_AUTH_HASH=unused sh verification/credit-roles/check-isolation.sh $(ROLE_COMPOSE) -f compose.credit-roles.yaml -f compose.credit-public.yaml

# Back to desks without a sign-in on this machine's loopback.
credit-public-down: $(ROLE_TOKEN)
	@CREDIT_PUBLIC_DOMAIN=unused CREDIT_DESK_ENV_FILE=/dev/null CREDIT_EXPLORER_AUTH_HASH=unused $(CREDIT_PUBLIC) rm --stop --force credit-caddy
	@$(ROLE_EXPLORER) up --detach --no-deps --no-build --wait explorer-backend explorer-frontend router
	@$(CREDIT_ROLES) up --detach --no-deps --no-build $(CREDIT_DESKS)
