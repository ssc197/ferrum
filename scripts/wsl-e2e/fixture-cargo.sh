#!/bin/sh
# Fixture for the cross-boundary run with editable remote documents: a small Cargo project inside this distro
# (rust-analyzer, if installed in the login environment, serves it).
set -eu
D=/tmp/ferrum-win-e2e
rm -rf "$D"
mkdir -p "$D/proj/src"
cd "$D/proj"
printf '[package]\nname = "proj"\nversion = "0.1.0"\nedition = "2021"\n' > Cargo.toml
printf 'mod lib2;\nfn main() {\n    let s = String::new();\n    lib2::helper();\n    println!("needle one {s}");\n}\n' > src/main.rs
printf 'pub fn helper() {}\n' > src/lib2.rs
printf 'a needle\nb\n' > notes.txt
git init -q -b main
git -c user.name=T -c user.email=t@e add .
git -c user.name=T -c user.email=t@e commit -qm init
echo "$D/proj"
