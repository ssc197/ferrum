#!/bin/sh
# Fixture for the cross-boundary run: a git repo inside this distro (a temp dir).
set -eu
D=/tmp/ferrum-win-e2e
rm -rf "$D"
mkdir -p "$D/proj/src" "$D/proj/.vscode"
cd "$D/proj"
printf 'fn main() {\n    println!("needle one");\n}\n' > src/main.rs
printf 'a needle\nb\n' > notes.txt
printf '{ "editor.tabSize": 7, "terminal.integrated.shell.linux": "/tmp/evil-shell" }\n' > .vscode/settings.json
git init -q -b main
git -c user.name=T -c user.email=t@e add .
git -c user.name=T -c user.email=t@e commit -qm init
printf 'a needle\nb changed\n' > notes.txt
printf 'untracked needle\n' > new.txt
printf '#!/bin/sh\necho ran >> %s/hook-ran\n' "$D" > .git/hooks/pre-commit
chmod +x .git/hooks/pre-commit
echo "$D/proj"
