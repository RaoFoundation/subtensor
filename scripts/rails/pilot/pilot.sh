#!/usr/bin/env bash
# The commands of the rails pilot: an unofficial test of the canonical rails with real
# USDC on Base and a copy of Bittensor as the hub. docs/guides/bridge-pilot.mdx is the
# runbook: it gives these commands in their order.
#
# On the machine that runs the pilot's services, next to the hub's node:
#
#   pilot.sh tools                  what this machine needs, and the SDK's environment
#   pilot.sh keys                   makes the keys of the pilot's accounts
#   pilot.sh hub                    the hub's side: the transport and the gateway
#   pilot.sh services BASE.json     writes what the services read
#   pilot.sh up                     starts the signers, the relayer and the keeper
#   pilot.sh connect                root's calls that connect the hub to Base
#   pilot.sh pool                   puts the first liquidity into the pool
#   pilot.sh site                   builds the page and starts it
#   pilot.sh status                 what is deployed, and what each account holds
#   pilot.sh logs [SERVICE]         the services' last lines
#   pilot.sh pause                  the guardian stops the portal, at once
#   pilot.sh resume --schedule      the owners ask the timelock to resume it
#   pilot.sh resume --execute       48 hours later
#   pilot.sh redeem ADDRESS DOLLARS root's account turns tUSD into USDC for ADDRESS
#   pilot.sh down                   stops the services
#
# On the machine that holds the key of a funded account on Base:
#
#   pilot.sh base --key-file KEY --box BOX.json [--fork | --broadcast]
#   pilot.sh seed --key-file KEY    the pool's first liquidity
#   pilot.sh smoke --key-file KEY   a dollar or two through every path
#
# The pilot's state is in ~/rails-pilot, or $PILOT_HOME: its keys, each in a file that
# only this user can read, and what each step wrote. Nothing of it is in the repository.
set -euo pipefail

PILOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" &>/dev/null && pwd)"
REPO="$(cd "$PILOT_DIR/../../.." &>/dev/null && pwd)"
export PILOT_HOME="${PILOT_HOME:-$HOME/rails-pilot}"
export PATH="$HOME/.foundry/bin:$HOME/.local/bin:$HOME/.cargo/bin:$PATH"
# Node.js from nvm, if this user has it: a service starts without the shell's profile.
if ! command -v node >/dev/null && [[ -s "$HOME/.nvm/nvm.sh" ]]; then
    set +u
    # shellcheck disable=SC1091
    source "$HOME/.nvm/nvm.sh" >/dev/null
    set -u
fi

WEBSITE="$REPO/website"
PAGE_PACKAGE="@raofoundation/bittensor-website"
UNITS=(rails-pilot-keeper rails-pilot-site)

say() { printf '[pilot] %s\n' "$*"; }
die() { printf '[pilot] error: %s\n' "$*" >&2; exit 1; }

# Runs one of the pilot's Python scripts in the SDK's environment.
py() { # script [arguments]
    local script="$1"
    shift
    [[ -d "$REPO/sdk/python/.venv" ]] || die "the SDK's environment is missing: run \`pilot.sh tools\`"
    (cd "$REPO/sdk/python" && PYTHONPATH="$PILOT_DIR:$PILOT_DIR/.." \
        exec uv run --no-sync python "$PILOT_DIR/$script" "$@")
}

# The agents run as this user: see compose.yaml.
compose() {
    PILOT_UID="$(id -u)" PILOT_GID="$(id -g)" \
        docker compose --project-name rails-pilot --file "$PILOT_DIR/compose.yaml" "$@"
}

# Whether systemd runs this machine's services.
has_systemd() { [[ -d /run/systemd/system ]]; }

# Installs a unit of this directory, with this user and this machine's paths.
install_unit() { # name
    sed -e "s|/home/const/subtensor|$REPO|g" -e "s|/home/const/rails-pilot|$PILOT_HOME|g" \
        -e "s|^User=const$|User=$(id -un)|" "$PILOT_DIR/$1.service" |
        sudo tee "/etc/systemd/system/$1.service" >/dev/null
    sudo systemctl daemon-reload
}

# Starts a service: a unit where systemd runs, a background process elsewhere.
start_service() { # unit command
    if has_systemd; then
        install_unit "$1"
        sudo systemctl enable "$1" >/dev/null 2>&1
        sudo systemctl restart "$1"
    else
        stop_service "$1"
        mkdir -p "$PILOT_HOME/run" "$PILOT_HOME/logs"
        setsid nohup "$PILOT_DIR/pilot.sh" "$2" >"$PILOT_HOME/logs/$1.log" 2>&1 &
        echo $! >"$PILOT_HOME/run/$1.pid"
    fi
    # A service that cannot start stops within seconds: say so now, with its last lines.
    sleep 5
    if ! service_runs "$1"; then
        "$PILOT_DIR/pilot.sh" logs "${1#rails-pilot-}" 30 || true
        die "$1 did not stay up: its last lines are above"
    fi
    say "started $1"
}

service_runs() { # unit
    if has_systemd; then
        sudo systemctl is-active --quiet "$1"
    else
        [[ -f "$PILOT_HOME/run/$1.pid" ]] && kill -0 "$(cat "$PILOT_HOME/run/$1.pid")" 2>/dev/null
    fi
}

stop_service() { # unit
    if has_systemd; then
        sudo systemctl disable --now "$1" >/dev/null 2>&1 || true
    elif [[ -f "$PILOT_HOME/run/$1.pid" ]]; then
        local pid
        pid="$(cat "$PILOT_HOME/run/$1.pid")"
        rm -f "$PILOT_HOME/run/$1.pid"
        kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null || true
    fi
}

tools() {
    local missing=()
    for tool in git curl uv node npm cargo cc; do
        command -v "$tool" >/dev/null || missing+=("$tool")
    done
    if command -v node >/dev/null && (($(node --version | sed 's/^v\([0-9]*\).*/\1/') < 24)); then
        missing+=("node 24 (this is $(node --version))")
    fi
    command -v forge >/dev/null || missing+=("forge and anvil (Foundry)")
    if ((${#missing[@]})); then
        say "not installed, or not on PATH: ${missing[*]}"
        say "  uv:       curl -LsSf https://astral.sh/uv/install.sh | sh"
        say "  cargo:    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
        say "  cc:       sudo apt-get install -y build-essential"
        say "  Node.js:  https://github.com/nvm-sh/nvm, then \`nvm install 24\`"
        say "  Foundry:  curl -L https://foundry.paradigm.xyz | bash, then \`foundryup\`"
        die "install them, open a new shell, and run \`pilot.sh tools\` again"
    fi
    # The services' machine also needs Docker with its compose plugin.
    if ! docker compose version >/dev/null 2>&1; then
        say "no \`docker compose\` here. The services' machine needs it:"
        say "  sudo apt-get install -y docker.io docker-compose-v2 && sudo usermod -aG docker $(id -un)"
        say "  then log in again. A machine that only deploys the side of Base does not need it."
    elif ! docker ps >/dev/null 2>&1; then
        say "this user cannot reach Docker: sudo usermod -aG docker $(id -un), then log in again"
    fi
    if [[ ! -d "$REPO/sdk/python/.venv" ]]; then
        # The SDK's core is a Rust package of this repository: uv compiles it here.
        say "making the SDK's Python environment: this compiles for some minutes"
        (cd "$REPO/sdk/python" && uv sync --locked --all-extras --dev)
    fi
    mkdir -p "$PILOT_HOME" && chmod 700 "$PILOT_HOME"
    say "this machine has what the pilot needs. Its state is in $PILOT_HOME"
}

site() {
    [[ -f "$PILOT_HOME/site.env" ]] || die "no page settings yet: run \`pilot.sh services BASE.json\`"
    set -a
    # shellcheck disable=SC1091
    source "$PILOT_HOME/site.env"
    set +a
    say "installing what the website is built from: this takes some minutes"
    (cd "$WEBSITE" && corepack yarn install --immutable) >"$PILOT_HOME/logs/site-install.log" 2>&1 ||
        { tail -n 30 "$PILOT_HOME/logs/site-install.log"; die "the website's packages did not install"; }
    say "building the page"
    (cd "$WEBSITE" && corepack yarn turbo run build --filter="$PAGE_PACKAGE") \
        >"$PILOT_HOME/logs/site-build.log" 2>&1 ||
        { tail -n 40 "$PILOT_HOME/logs/site-build.log"; die "the page did not build"; }
    start_service rails-pilot-site site-serve
    say "the page is at http://$(py box.py setting site.listen):$(py box.py setting site.port)/swap"
    say "the world reads it at $(py box.py setting site.url)/swap"
}

[[ $# -gt 0 ]] || { sed -n '2,/^set -euo/p' "${BASH_SOURCE[0]}" | sed '$d; s/^# \{0,1\}//'; exit 1; }
command="$1"
shift
mkdir -p "$PILOT_HOME/logs"
case "$command" in
    tools) tools ;;
    keys | hub | services | connect | pool | status | pause | resume | redeem) py box.py "$command" "$@" ;;
    base) py base.py "$@" ;;
    seed) py smoke.py seed "$@" ;;
    smoke) py smoke.py run "$@" ;;
    up)
        [[ -f "$PILOT_HOME/agents/agent-config.json" ]] ||
            die "nothing to run yet: \`pilot.sh services BASE.json\` first"
        compose up --detach --remove-orphans
        start_service rails-pilot-keeper keeper
        say "the signers, the relayer and the keeper run. Their logs: \`pilot.sh logs\`"
        ;;
    down)
        for unit in "${UNITS[@]}"; do stop_service "$unit"; done
        compose down
        say "the pilot's services are stopped. Its contracts and its keys are as they were"
        ;;
    logs)
        if [[ $# -gt 0 && "$1" != keeper && "$1" != site ]]; then
            compose logs --tail "${2:-40}" "$1"
        elif [[ $# -gt 0 ]]; then
            if has_systemd; then
                sudo journalctl --unit "rails-pilot-$1" --lines "${2:-40}" --no-pager
            else
                tail -n "${2:-40}" "$PILOT_HOME/logs/rails-pilot-$1.log"
            fi
        else
            compose ps
            "$PILOT_DIR/pilot.sh" logs keeper 15
            compose logs --tail 5 relayer
        fi
        ;;
    site) site ;;
    # What the units run.
    keeper) py keeper.py ;;
    site-serve)
        cd "$WEBSITE"
        exec corepack yarn workspace "$PAGE_PACKAGE" start \
            --hostname "$(py box.py setting site.listen)" --port "$(py box.py setting site.port)"
        ;;
    *) die "no command \`$command\`: run pilot.sh without arguments for the list" ;;
esac
