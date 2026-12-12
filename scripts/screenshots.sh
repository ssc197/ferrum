#!/usr/bin/env bash
# Regenerates the README pictures in assets/screenshots/.
#
#   scripts/screenshots.sh [--out DIR] [--only NAME[,NAME...]]
#
# Every picture is a render of the real interface: a debug build of `ferrum` runs in its
# scripted headless mode (`--script`, see crates/ferrum/src/script.rs) with the CPU renderer and
# writes the PNG with the `shot` step. No display and no GPU are needed.
#
# What the pictures show is made up, and made here:
#   - the project is the small crate in assets/screenshots/demo/, copied to a temporary home as
#     ~/projects/orbit and committed twice to a new git repository (branch `main`);
#   - the agents are the stand-in programs of the test suite (`ferrum-fake-claude`,
#     `ferrum-fake-codex`), put on PATH as `claude` and `codex`; they play the conversation written
#     below. The real `claude` and `codex` are never started, and nothing uses the network;
#   - the Vault keys are typed into a new vault that is protected by a passphrase and lives in the
#     temporary home. No system key store is used (FERRUM_TEST_KEYSTORE=none).
#
# Nothing of the machine it runs on may get into a picture, so the run happens in a private mount
# namespace (`unshare --user --mount`) where /home holds only the temporary home, as /home/dev.
# The interface shows some absolute paths (an agent's tool rows, the Welcome page); there they
# read /home/dev/projects/orbit on every machine.
#
# Needs: Linux, bash, git, awk, `unshare` from util-linux with unprivileged user namespaces
# allowed, and cargo (or FERRUM_BIN_DIR=<a directory with the debug `ferrum` and the
# `ferrum-fake-*` programs>, which skips the build). A debug build is required: the script steps
# and the test key store used here are compiled only into debug builds.
#
# Window: 1280x800 at scale 2, so each PNG is 2560x1600 pixels. Fonts: the ones inside the binary.
# Not the same on every run: the Welcome page greets by the time of day, and the Activity list
# of a chat prints how many tenths of a second each step took.

set -euo pipefail

REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SIZE=1280x800
SCALE=2
ALL="editor editor-light welcome chat chat-review agent-mode vault terminal-chat"

# ------------------------------------------------------------------ inside the namespace

# The demo conversation. `claude` answers by the text of the message; `codex` has one turn.
write_scenarios() {
    local proj=$1 bin=$2 tmp=$3
    json_text() { awk 'BEGIN { ORS = "" } { gsub(/\\/, "\\\\"); gsub(/"/, "\\\""); print $0 "\\n" }' "$1"; }
    # The method the agent adds to src/table.rs.
    cat > "$tmp/method.rs" <<'EOF'

    /// Renders the rows as a JSON array of objects keyed by the lowercased header.
    pub fn to_json(&self) -> String {
        let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let mut objects = Vec::new();
        for row in &self.rows {
            let fields: Vec<String> =
                self.headers.iter().zip(row).map(|(h, cell)| format!("{}: {}", quote(&h.to_lowercase()), quote(cell))).collect();
            objects.push(format!("  {{ {} }}", fields.join(", ")));
        }
        format!("[\n{}\n]\n", objects.join(",\n"))
    }
EOF
    printf '        out\n    }\n}\n' > "$tmp/old.txt"
    { printf '        out\n    }\n'; cat "$tmp/method.rs"; echo "}"; } > "$tmp/new.txt"
    { head -n -1 "$proj/src/table.rs"; cat "$tmp/method.rs"; echo "}"; } > "$tmp/after.rs"
    local edit
    edit="{\"file_path\":\"$proj/src/table.rs\",\"old_string\":\"$(json_text "$tmp/old.txt")\",\"new_string\":\"$(json_text "$tmp/new.txt")\"}"
    cat > "$bin/claude.json" <<EOF
{"by_text": {
"Explain how the config file is parsed": [
  {"text": "\`config::parse\` reads the text line by line. Blank lines and lines that start with \`#\` are skipped; every other line must be \`name = host:port\`.\n\nA line that does not fit returns a \`ParseError\` with its line number, and \`main\` prints it with the file name."}
],
"Add a --json flag that prints the table as JSON": [
  {"emit": {"type":"assistant","message":{"id":"m_read","role":"assistant","content":[{"type":"tool_use","id":"toolu_r1","name":"Read","input":{"file_path":"$proj/src/table.rs"}}]},"parent_tool_use_id":null,"session_id":"\$SID"}},
  {"emit": {"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_r1","content":"(the file)"}]},"parent_tool_use_id":null,"session_id":"\$SID"}},
  {"text": "The table is built in \`service_table\` and printed with \`Table::render\`. I will add a \`to_json\` method next to \`render\`, so both outputs come from the same rows.\n\nEach row becomes one object, keyed by the lowercased header. The change is in \`src/table.rs\`."},
  {"emit": {"type":"assistant","message":{"id":"m_edit","role":"assistant","content":[{"type":"tool_use","id":"toolu_e1","name":"Edit","input":$edit}]},"parent_tool_use_id":null,"session_id":"\$SID"}},
  {"ask": {"subtype":"can_use_tool","tool_name":"Edit","tool_use_id":"toolu_e1","input":$edit}, "id": "r1",
   "allow": [{"write": {"path": "src/table.rs", "content": "$(json_text "$tmp/after.rs")"}},
             {"emit": {"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_e1","content":"The file has been updated."}]},"parent_tool_use_id":null,"session_id":"\$SID"}},
             {"text": "Added \`Table::to_json\` in \`src/table.rs\`. \`main.rs\` does not read \`--json\` yet, and I did not run the tests."}],
   "deny": [{"text": "Not changed."}]}
]}}
EOF
    cat > "$bin/codex.json" <<'EOF'
{"turns": [[{"text": "`tests/smoke.rs` runs the built program twice: once on `orbit.conf`, where it checks that the names are sorted, and once on a missing file, where it checks the exit code and the message."}]]}
EOF
}

inside() {
    local work=$1 bindir=$2 only=$3
    PATH=/usr/bin:/bin
    # The programs first (the build directory may be under /home), then the empty /home.
    mount --bind "$bindir" "$work/tools"
    mount --bind "$REPO/assets/screenshots/demo" "$work/demo"
    mount -t tmpfs none /home
    mkdir /home/dev
    mount --bind "$work/home" /home/dev

    local home=/home/dev
    local proj=$home/projects/orbit cfg=$home/.ferrum-pictures/config state=$home/.ferrum-pictures/state
    local out=$work/out steps=$work/steps
    mkdir -p "$home/projects" "$home/bin" "$cfg" "$state" "$out" "$steps" "$work/tmp"

    # The project: two commits on `main`, with fixed dates so the hashes in the terminal are fixed.
    cp -r "$work/demo" "$proj"
    mkdir -p "$home/projects/relay/src" "$home/projects/atlas-docs"
    echo 'fn main() {}' > "$home/projects/relay/src/main.rs"
    echo '# atlas-docs' > "$home/projects/atlas-docs/README.md"
    (
        cd "$proj"
        export HOME=$home GIT_CONFIG_NOSYSTEM=1
        export GIT_AUTHOR_NAME=dev GIT_AUTHOR_EMAIL=dev@example.com GIT_COMMITTER_NAME=dev GIT_COMMITTER_EMAIL=dev@example.com
        export GIT_AUTHOR_DATE=2026-01-05T10:00:00Z GIT_COMMITTER_DATE=2026-01-05T10:00:00Z
        git init -q -b main .
        git add Cargo.toml README.md orbit.conf src/main.rs src/config.rs
        git commit -q -m "Parse the config file"
        export GIT_AUTHOR_DATE=2026-01-06T10:00:00Z GIT_COMMITTER_DATE=2026-01-06T10:00:00Z
        git add -A
        git commit -q -m "Print the services as a table"
    )

    # The shell of the terminal pictures: a prompt without a user or machine name.
    printf '%s\n' "PS1='\\w \$ '" > "$home/.bashrc"
    touch "$home/.sudo_as_admin_successful"

    # The stand-in agents and their conversation.
    ln -s "$work/tools/ferrum-fake-claude" "$home/bin/claude"
    ln -s "$work/tools/ferrum-fake-codex" "$home/bin/codex"
    write_scenarios "$proj" "$home/bin" "$work/tmp"

    settings() { # settings <theme>
        cat > "$cfg/settings.json" <<EOF
{
  "workbench.colorTheme": "$1",
  "ferrum.startupMode": "ide",
  "ferrum.agent.defaultAgent": "claude-code",
  "ferrum.features.languageServers": false
}
EOF
    }

    ferrum() { # ferrum <steps file> [arguments...]
        local file=$1
        shift
        env -i HOME=$home USER=dev LOGNAME=dev SHELL=/bin/bash LANG=C.UTF-8 TZ=UTC PATH="$home/bin:/usr/bin:/bin" \
            GIT_CONFIG_NOSYSTEM=1 FERRUM_CONFIG_DIR="$cfg" FERRUM_STATE_DIR="$state" FERRUM_LOG=warn \
            FERRUM_RENDERER=software FERRUM_RASTER_THREADS=1 FERRUM_TEST_KEYSTORE=none \
            "$work/tools/ferrum" --size "$SIZE" --scale "$SCALE" --script "$file" "$@"
    }

    wanted() { [[ ",$only," == *",$1,"* ]]; }

    # Every picture starts from the same stored window layout.
    fresh() {
        rm -rf "$cfg"
        cp -a "$work/config.base" "$cfg"
        settings "${1:-Ferrum Forge}"
    }

    # ---- preparation (no picture): the recent folders, the trusted project, two earlier chats.
    settings "Ferrum Forge"
    printf 'settle\n' > "$steps/open.txt"
    ferrum "$steps/open.txt" --no-render "$home/projects/relay"
    ferrum "$steps/open.txt" --no-render "$home/projects/atlas-docs"
    cat > "$steps/prepare.txt" <<EOF
settle
cmd workbench.trust.set {"trusted": true}
settle
cmd workbench.action.chat.open
wait-for 30000 /agent/availKind/claude-code == "ready"
settle
cmd workbench.action.chat.submit {"text": "Explain how the config file is parsed"}
wait-for 30000 /agent/conns/0/turns/0/running == false
settle
cmd workbench.action.chat.newChat {"agent": "codex"}
wait-for 30000 /agent/availKind/codex == "ready"
settle
cmd workbench.action.chat.submit {"text": "What does the smoke test cover?"}
wait-for 30000 /agent/history/indexEntries >= 2
wait 2000
settle
cmd workbench.action.chat.close
cmd notifications.clearAll
settle
EOF
    ferrum "$steps/prepare.txt" --no-render "$proj"
    cp -a "$cfg" "$work/config.base"

    # ---- editor.png, editor-light.png: Explorer, two tabs, a Rust file, the terminal.
    editor_steps() {
        cat <<EOF
settle
cmd workbench.action.terminal.toggleTerminal
wait-term 20000 orbit \$
type git log --oneline
key enter
wait-term 10000 Parse the config file
type ls
key enter
wait-term 10000 Cargo.toml
settle
cmd workbench.action.focusActiveEditorGroup
move 640 300
settle
wait 300
settle
shot $out/$1.png
EOF
    }
    if wanted editor; then
        fresh
        editor_steps editor > "$steps/editor.txt"
        ferrum "$steps/editor.txt" "$proj" "$proj/src/config.rs" "$proj/src/main.rs"
    fi
    if wanted editor-light; then
        fresh "Ferrum Light"
        editor_steps editor-light > "$steps/editor-light.txt"
        ferrum "$steps/editor-light.txt" "$proj" "$proj/src/config.rs" "$proj/src/main.rs"
    fi

    # ---- welcome.png: the Welcome page of a window without a folder.
    if wanted welcome; then
        fresh
        cat > "$steps/welcome.txt" <<EOF
settle
wait 300
settle
shot $out/welcome.png
EOF
        ferrum "$steps/welcome.txt" --new-window
    fi

    # ---- chat.png, chat-review.png, agent-mode.png: one run and one conversation. The agent
    # reads src/table.rs, asks before it edits the file, and the edit is allowed once. Then the
    # same window switches to Agent Mode, so the three pictures show the same chat.
    if wanted chat || wanted chat-review || wanted agent-mode; then
        fresh
        cat > "$steps/chat.txt" <<EOF
settle
cmd workbench.action.toggleSidebarVisibility
cmd workbench.action.chat.open
wait-for 30000 /agent/availKind/claude-code == "ready"
settle
cmd workbench.action.chat.newChat {"agent": "claude-code"}
settle
cmd workbench.action.chat.submit {"text": "Add a --json flag that prints the table as JSON"}
wait-for 30000 /agent/cards >= 1
wait-for 30000 /chat/cards/0/options/1/rect != null
settle
advance 600
click-at /chat/cards/0/options/1/rect
wait-for 30000 /agent/conns/0/turns/0/running == false
settle
cmd workbench.action.focusActiveEditorGroup
key ctrl+g
type 41
key enter
settle
cmd workbench.action.chat.open
mouseleave
wait 1500
settle
shot $out/chat.png
cmd agent.reviewLastTurn
settle
wait 2500
settle
shot $out/chat-review.png
cmd ferrum.mode.agent
settle
cmd ferrum.agentMode.toggleChanges
settle
wait 1500
settle
shot $out/agent-mode.png
EOF
        ferrum "$steps/chat.txt" "$proj" "$proj/src/main.rs" "$proj/src/table.rs"
        (cd "$proj" && HOME=$home GIT_CONFIG_NOSYSTEM=1 git checkout -q -- src/table.rs)
    fi

    # ---- vault.png: a new vault under a passphrase, four keys added with "Add key".
    if wanted vault; then
        fresh
        add_key() { # add_key <name> <address> <key> <keys afterwards>
            cat <<EOF
cmd vault.addKey
wait-for 10000 /vault/quick/focus == "name"
settle
text $1
key tab
text $2
key tab
text $3
settle
key enter
wait-for 30000 /vault/counts/templates == $4
settle
cmd notifications.clearAll
EOF
        }
        {
            cat <<EOF
settle
cmd workbench.view.vault
wait-for 30000 /vault/loaded == true
cmd vault.setPassphrase
wait-for 10000 /modal != null
advance 500
key tab
key enter
wait-for 10000 /quickInput/mode == "secret"
text a passphrase for the pictures
key enter
wait 500
wait-for 10000 /quickInput/mode == "secret"
text a passphrase for the pictures
key enter
wait-for 30000 /vault/file/state == "open"
settle
EOF
            add_key staging-api https://staging.example.test/v1 made-up-key-0000000000000000000001 1
            add_key payments-test https://payments.example.test/api made-up-key-0000000000000000000002 2
            add_key maps https://maps.example.test/v2 made-up-key-0000000000000000000003 3
            add_key search-index https://search.example.test made-up-key-0000000000000000000004 4
            cat <<EOF
drag 312 400 640 400
settle
click-at /vault/tree/list/0/rect
settle
key right
settle
move 900 500
wait 500
settle
shot $out/vault.png
EOF
        } > "$steps/vault.txt"
        ferrum "$steps/vault.txt" "$proj" "$proj/src/main.rs"
    fi

    # ---- terminal-chat.png: the Terminal entry of the chat's agent menu, running the shell.
    if wanted terminal-chat; then
        fresh
        cat > "$steps/terminal-chat.txt" <<EOF
settle
cmd workbench.action.chat.open
settle
cmd agent.test.welcome {"do": "pick", "agent": "term:_shell"}
wait-for 30000 /agent/terminal/chats/0/state == "running"
wait 1500
settle
type git status --short --branch
key enter
wait 1000
type cat orbit.conf
key enter
wait 1500
settle
mouseleave
settle
shot $out/terminal-chat.png
EOF
        ferrum "$steps/terminal-chat.txt" "$proj" "$proj/src/main.rs"
    fi
}

# ------------------------------------------------------------------ outside

if [[ ${1:-} == --inside ]]; then
    shift
    inside "$@"
    exit 0
fi

out=$REPO/assets/screenshots
only=${ALL// /,}
while (($#)); do
    case $1 in
        --out) out=$2; shift 2 ;;
        --only) only=$2; shift 2 ;;
        *) sed -n '2,5p' "${BASH_SOURCE[0]}" >&2; exit 2 ;;
    esac
done

if [[ -n ${FERRUM_BIN_DIR:-} ]]; then
    bindir=$FERRUM_BIN_DIR
else
    (cd "$REPO" && cargo build -p ferrum --bins)
    target=$(cd "$REPO" && cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
    bindir=$target/debug
fi
for program in ferrum ferrum-fake-claude ferrum-fake-codex; do
    [[ -x $bindir/$program ]] || { echo "screenshots: $bindir/$program is missing (a debug build of the ferrum package)" >&2; exit 1; }
done

unshare=$(PATH=/usr/bin:/bin command -v unshare) || { echo "screenshots: unshare (util-linux) is needed" >&2; exit 1; }
"$unshare" --user --map-root-user --mount /bin/true 2>/dev/null || { echo "screenshots: this system does not allow unprivileged user namespaces, which keep this machine's paths out of the pictures" >&2; exit 1; }

work=$(mktemp -d "${TMPDIR:-/tmp}/ferrum-pictures.XXXXXX")
# FERRUM_PICTURES_KEEP=1 leaves the temporary directory (the step files, the stand-ins' logs).
[[ -n ${FERRUM_PICTURES_KEEP:-} ]] && echo "screenshots: keeping $work" >&2 || trap 'rm -rf "$work"' EXIT
case $work in /home/*) echo "screenshots: the temporary directory must be outside /home (set TMPDIR)" >&2; exit 1 ;; esac
mkdir -p "$work/home" "$work/tools" "$work/demo" "$work/out"

"$unshare" --user --map-root-user --mount /bin/bash "${BASH_SOURCE[0]}" --inside "$work" "$bindir" "$only"

mkdir -p "$out"
for png in "$work"/out/*.png; do
    cp "$png" "$out/"
    echo "wrote $out/$(basename "$png")"
done
