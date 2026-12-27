#!/bin/bash
# Runs inside a privileged Ubuntu container; see tests/image.sh. $1: make, again, push or private. $2: who.
set -u
fails=0
ok() { echo "  ok   $1"; }
bad() { echo "  FAIL $1"; fails=$((fails + 1)); }
check() { if eval "$2" >/tmp/said 2>&1; then ok "$1"; else bad "$1"; sed 's/^/       /' /tmp/said | tail -30; fi; }
who=$2
as() { su - "$who" -c "cd $code && $1"; }
code=/home/$who/code
[ "$who" = ada ] || code=/home/$who/work/clones

if [ "$1" = make ] || [ "$1" = again ]; then
  export DEBIAN_FRONTEND=noninteractive
  { apt-get update && apt-get install -y git curl ca-certificates python3 file apache2-utils; } >/dev/null 2>&1 || { echo "FAIL apt"; exit 1; }
  /src/install.sh /new/nami >/dev/null 2>&1
  unsigned=; [ -f "$NAMI_CATALOG" ] && unsigned=--unsigned
  nami update --from "$NAMI_CATALOG" $unsigned >/tmp/update 2>&1 || { cat /tmp/update; echo "FAIL the catalog didn't load"; exit 1; }
  nami daemon 2>/tmp/daemon.log &
  sleep 1
  useradd -m -s /bin/bash "$who"
  mkdir -p "$code" && chown -R "$who:" "/home/$who"
  # (Nothing here is a container runtime.)
  check "no docker or podman here" "! command -v docker && ! command -v podman"
fi

projects="node python go rust script site"

if [ "$1" = make ]; then
  mkdir -p /out/a /out/repos && chown "$who:" /out/a /out/repos
  cp -r /src/tests/fixtures/image/. "$code/" && chown -R "$who:" "$code"
  as 'git config --global user.name Ada && git config --global user.email ada@example.org && git config --global init.defaultBranch main'
  # A secret of each kind: sealed, plain in the environment, and files.
  as 'cd node && nami secret key >/dev/null 2>&1; nami secret allow ada "$(nami secret key 2>/dev/null | grep -o "age1[0-9a-z]*")" >/dev/null 2>&1; nami secret seal project.nami' >/tmp/seal 2>&1
  check "the sealed secret is sealed" "! grep -q hunter2-sealed $code/node/project.nami && grep -q 'STRIPE secret' $code/node/project.nami"
  for p in $projects; do
    as "cd $p && git init -q && printf '.env\nnode_modules/\ndist/\n' > .gitignore"
  done
  as 'cd node && nami run -- npm install --package-lock-only' >/tmp/said 2>&1 || cat /tmp/said
  as 'cd python && nami run -- uv lock' >/tmp/said 2>&1 || cat /tmp/said
  as 'cd rust && nami run -- cargo generate-lockfile' >/tmp/said 2>&1 || cat /tmp/said
  as 'cd node && echo STRIPE=hunter2 > .env && openssl genrsa 2048 > server.pem 2>/dev/null; echo "nothing" > notes.txt; git add -A && git reset -q notes.txt'
  # nami.lock first, so what's committed has it and the commit is what the image names.
  for p in $projects; do as "cd $p && nami image --dry-run" >"/tmp/dry-$p" 2>&1 || { echo "FAIL $p: --dry-run"; tail -20 "/tmp/dry-$p"; }; done
  for p in $projects; do as "cd $p && git add -A . ':!notes.txt' 2>/dev/null; git add project.nami nami.lock; GIT_COMMITTER_DATE=2026-12-01T12:00:00Z git commit -qm 'The shop' --date 2026-12-01T12:00:00Z && git clone -q --bare . /out/repos/$p.git"; done
  check "--dry-run lists the files, and writes no image" "grep -q '/app/server.js' /tmp/dry-node && grep -q -- '-glibc-' /tmp/dry-node && ! ls $code/node/*.tar"
  for p in $projects; do
    check "nami image makes $p" "as 'cd $p && nami image --locked --tag nami-image-test-$p:1 -o /out/a/$p.tar --json --sbom /out/a/$p.spdx.json 2>/out/a/$p.said > /out/a/$p.json' || { cat /out/a/$p.said; false; }"
    sed 's/^/       /' "/out/a/$p.said" | grep -E '^ +(✓|sha256|linux|starts|app|packages|largest|left out|note)' | cut -c1-200
    python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["digest"])' "/out/a/$p.json" > "/out/a/$p.digest"
  done
  said() { python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); i=d["images"][0]; left=[l["what"] for l in d["left_out"]]; assert eval(sys.argv[2]), (left, i)' "/out/a/$1.json" "$2"; }
  check "node: a sealed secret, a password, .env and a private key are left out, by name" "said node 'all(w in left for w in [\"STRIPE\", \"DB_PASSWORD\", \"server.pem\"])'"
  check "no secret's value is in any image or message, nor the name of her home" "! grep -l hunter2 /out/a/*.json /out/a/*.said && ! (mkdir -p /tmp/x && for t in /out/a/*.tar; do rm -rf /tmp/x/*; tar -xf \$t -C /tmp/x; for b in /tmp/x/blobs/sha256/*; do { zcat \$b 2>/dev/null || cat \$b; } | grep -a -q -e hunter2 -e /home/ada && echo \$t \$b; done; done | grep .)"
  check "node: devDependencies aren't in it" "tar -xOf /out/a/node.tar index.json >/dev/null && as 'cd node && nami image --dry-run 2>/dev/null' > /tmp/l && grep -q 'app/node_modules/ms/index.js' /tmp/l && ! grep -q 'app/node_modules/is-number' /tmp/l"
  check "rust: the compiler isn't in it" "said rust 'not any(\"rustc\" in p[\"path\"] or \"-gcc-1\" in p[\"path\"].replace(\"-lib\", \"\") and not p[\"path\"].endswith((\"-lib\", \"-libgcc\")) for p in i[\"packages\"])'"
  check "rust and go: small" "said rust 'i[\"size\"] < 40e6' && said go 'i[\"size\"] < 45e6'"
  check "site: the outputs of the task build, alone" "said site 'i[\"app\"][\"files\"] == 1 and i[\"app_from\"] == \"the outputs of the task build\"'"
  check "the commit is in its labels, and its time is the image's" "said go 'len(i[\"labels\"][\"revision\"]) == 40 and i[\"labels\"][\"created\"] == \"2026-12-01T12:00:00Z\"'"
  check "never more than 100 layers" "for p in $projects; do said \$p 'len(i[\"layers\"]) <= 100' || exit 1; done"
  check "the SPDX list has every package" "python3 -I -c 'import json; s=json.load(open(\"/out/a/node.spdx.json\")); i=json.load(open(\"/out/a/node.json\"))[\"images\"][0]; assert len(s[\"packages\"]) == len(i[\"packages\"]) + 1 and s[\"spdxVersion\"] == \"SPDX-2.3\"'"

  echo "== what changes with the app"
  check "a changed file changes one layer" "as 'cd node && sed -i s/shop/store/ server.js && nami image -o /tmp/n2.tar --json 2>/dev/null > /tmp/n2.json && git checkout -q server.js' && python3 -I -c 'import json; a,b=[{l[\"digest\"] for l in json.load(open(f))[\"images\"][0][\"layers\"]} for f in (\"/out/a/node.json\", \"/tmp/n2.json\")]; assert len(b - a) == 1, b - a'"
  check "and with changes, it names no commit" "! grep -q revision /tmp/n2.json"

  echo "== what it refuses"
  refuses() { check "$1" "! as '$2' >/tmp/r 2>&1 && cat /tmp/r && grep -q -- '$3' /tmp/r"; }
  refuses "a command that takes a shell" 'cd node && nami image --run "node server.js \$PORT" -o /tmp/r.tar' "--shell"
  refuses "npm start, which runs a shell" 'cd node && nami image --run "npm start" -o /tmp/r.tar' '--run "node server.js"'
  refuses "a program that isn't in it" 'cd node && nami image --run "ruby x.rb" -o /tmp/r.tar' "ruby isn.t in the image"
  refuses "a file that isn't in it" 'cd node && nami image --run "node dist/x.js" -o /tmp/r.tar' "dist/x.js, which isn.t in the image"
  refuses "a secret file asked for by name" 'cd node && nami image --files .env -o /tmp/r.tar' "is a secret"
  refuses "a secret variable" 'cd node && nami image --env API_TOKEN=x -o /tmp/r.tar' "looks like a secret"
  check "with --shell, the shell steps aside for the program" "as 'cd node && nami image --shell --run \"node server.js \\\$X\" --json --dry-run 2>/dev/null' | python3 -I -c 'import json,sys; assert json.load(sys.stdin)[\"images\"][0][\"entrypoint\"] == [\"/bin/sh\", \"-c\", \"exec node server.js \$X\"]'"

  if [ -n "${ARM:-}" ]; then
    echo "== for ARM, on x86_64"
    check "nami image --arch arm (the script: a Python from the ARM catalog)" "as 'cd script && nami image --arch arm --tag nami-image-test-arm:1 -o /out/a/arm.tar --json 2>/out/a/arm.said > /out/a/arm.json' || { cat /out/a/arm.said; false; }"
    check "its programs are ARM's" "rm -rf /tmp/arm && mkdir -p /tmp/arm/root && tar -xf /out/a/arm.tar -C /tmp/arm && for b in /tmp/arm/blobs/sha256/*; do tar -xzf \$b -C /tmp/arm/root 2>/dev/null; chmod -R u+w /tmp/arm/root; done; file -L /tmp/arm/root/nix/store/*-python3-3*/bin/python3.* | tee /dev/stderr | grep -q 'ARM aarch64' && ! file -L /tmp/arm/root/nix/store/*/bin/* | grep -q x86-64 && grep -aq '\"architecture\":\"arm64\"' /tmp/arm/blobs/sha256/*"
    check "nami.lock keeps ARM's packages beside x86_64's" "grep -q aarch64-linux $code/script/nami.lock && as 'cd script && nami image --arch arm --locked --dry-run' "
    check "node for ARM too: npm's packages for that processor" "as 'cd node && nami image --arch arm --dry-run' && as 'cd node && git diff --quiet server.js && git checkout -q nami.lock'"
    refuses "a program compiled here for another processor" 'cd rust && nami image --arch arm -o /tmp/r.tar' "ubuntu-24.04-arm"
  fi
fi

if [ "$1" = again ]; then
  mkdir -p /out/b && chown "$who:" /out/b
  git config --system --add safe.directory '*'
  for p in $projects; do
    as "git clone -q /out/repos/$p.git $p-again"
    check "nami image makes $p" "as 'cd $p-again && nami image --locked --tag nami-image-test-$p:1 -o /out/b/$p.tar --json 2>/tmp/said-$p > /out/b/$p.json' || { cat /tmp/said-$p; false; }"
    python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["digest"])' "/out/b/$p.json" > "/out/b/$p.digest"
  done
  # Last: this container's catalog is the Mac test's few packages from here on.
  echo "== what the Mac test makes (tests/mac/image.sh): the digests are the same there"
  nami update --from /src/tests/mac/index-x86_64-linux.json --unsigned >/dev/null 2>&1
  check "for ARM, x86_64 and both: their layout, their files, their digests" "as 'NAMI_FOR_INDEX=/src/tests/mac/index-aarch64-linux.json sh /src/tests/mac/image.sh ~/mac-image' && tail -5 /tmp/said"
fi

if [ "$1" = make ]; then htpasswd -Bbc /out/a/htpasswd ada hunter2 2>/dev/null; chmod 644 /out/a/htpasswd; fi

if [ "$1" = push ]; then
  check "nami image --push to a registry on localhost" "as 'cd node && nami image --locked --push $REGISTRY/ada/shop:1' | tee /tmp/pushed | grep -qx \"$REGISTRY/ada/shop@\$(cat /out/a/node.digest)\""
  check "again: every layer is there already" "as 'cd node && nami image --locked --push $REGISTRY/ada/shop:1 --json 2>/dev/null' | python3 -I -c 'import json,sys; s=json.load(sys.stdin)[\"sent\"]; assert s[\"layers\"] == 0 and s[\"there_already\"] > 5, s'"
  [ -z "${ARM:-}" ] || check "for x86 and ARM at once" "as 'cd script && nami image --push $REGISTRY/ada/script:1 --arch x86,arm'"
  check "no sign-in is written anywhere by it" "! find /home/$who/.docker /home/$who/.config/containers 2>/dev/null | grep ."
fi

if [ "$1" = private ]; then
  # (The sign-in is of this test's own registry and person.)
  check "a registry that wants a sign-in: said, with what to run" "! as 'cd node && nami image --locked --push $REGISTRY/ada/shop:1' >/tmp/r 2>&1; cat /tmp/r; grep -q 'podman login $REGISTRY' /tmp/r"
  as "mkdir -p ~/.docker && printf '{\"auths\":{\"$REGISTRY\":{\"auth\":\"%s\"}}}' \$(printf ada:hunter2 | base64) > ~/.docker/config.json"
  check "with Docker's, it pushes, and says nothing of it" "as 'cd node && nami image --locked --push $REGISTRY/ada/shop:1' >/tmp/r 2>&1; cat /tmp/r; grep -q '✓ $REGISTRY/ada/shop:1' /tmp/r && ! grep -Eq 'hunter2|YWRhOmh1bnRlcjI' /tmp/r"
fi
[ "$fails" -eq 0 ]
