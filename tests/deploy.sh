#!/usr/bin/env bash
# `nami deploy` end to end: a config repo in one container (desk, as ada), and five servers beside
# it: web1 and web2 (Ubuntu), db1 (Debian) and app1 (Fedora), each booted with systemd and sshd,
# and edge1 (Alpine), which has neither systemd nor glibc. web1 and app1 are reached as root, web2
# as an admin whose sudo asks for nothing, db1 as an admin with no sudo at all, whom nami's daemon
# serves. It covers the first deploy with nami missing, plans and their hash, a group, a rollout
# that fails part way, contact lost to sshd and to a firewall, a deployer and a server's process
# that die, drift, an undo, secrets, agents, --json, and names that would fool ssh.
# usage: tests/deploy.sh <index.json.xz>   (NAMI=<binary>, default target/release/nami;
#        OLD_NAMI=<binary from before nami deploy>: app1 starts with it, and is updated;
#        KEEP=1 leaves the containers)
set -u
cd "$(dirname "$0")/.."
PATH="$PWD/tests/lib:$PATH"   # docker, or rootless podman where there is none
index=$(realpath "${1:?index}")
nami=$(realpath "${NAMI:-target/release/nami}")
P=nami-deploy-$$
echo "$P (process $$)"
B=http://desk:8000 V=9.9.8
if docker --version 2>/dev/null | grep -qi podman; then boot="--systemd=always"; else boot="--cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock"; fi

fails=0
out=$(mktemp)
ok() { echo "  ok   $1"; }
bad() { echo "  FAIL $1"; fails=$((fails + 1)); }
# (What check_fails ran printed is in $out for the checks after it; a check says what goes there.)
check() { if (eval "$2") >"$out.log" 2>&1; then ok "$1"; else bad "$1"; { cat "$out.log"; echo "--- before:"; cat "$out"; } | cut -c1-600 | tail -n 24 | sed 's/^/       /'; fi; }
check_fails() { if (eval "$2") >"$out" 2>&1; then bad "$1 (succeeded!)"; sed 's/^/       /' "$out" | tail -n 8; else ok "$1"; fi; }
said() { grep -qF -- "$1" "$out" || { echo "--- not said: $1"; cat "$out"; return 1; }; }
# A command in a server as root, past ssh; one as ada on her computer, in her repo.
on() { h=$1; shift; docker exec "$P-$h" sh -c "$*"; }
desk() { docker exec "$P-desk" su ada -c "cd ~/nami-config && $*"; }
commit() { desk "git add -A && git commit -qm $(printf %q "$1")"; }
clean_up() {
  rm -f "$out" "$out.log"
  [ -z "${KEEP:-}" ] || { echo "kept: $P-*"; return; }
  docker rm -f -t 0 "$P-desk" "$P-web1" "$P-web2" "$P-db1" "$P-app1" "$P-edge1" >/dev/null 2>&1
  docker network rm "$P" >/dev/null 2>&1
}
trap clean_up EXIT
trap 'exit 1' INT TERM

echo "== five servers and a desk"
image() { docker image inspect "$1" >/dev/null 2>&1 || docker build -q -t "$1" - >"$out" 2>&1 || { cat "$out"; exit 1; }; }
image nami-test-deploy-ubuntu <<'D'
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends systemd systemd-sysv dbus openssh-server openssh-client sudo git python3 curl openssl ca-certificates iproute2 xz-utils \
 && apt-get clean && rm -rf /var/lib/apt/lists/* && rm -f /etc/ssh/ssh_host_*
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
D
image nami-test-deploy-debian <<'D'
FROM debian:12
RUN apt-get update && apt-get install -y --no-install-recommends systemd systemd-sysv dbus openssh-server curl openssl ca-certificates iproute2 \
 && apt-get clean && rm -rf /var/lib/apt/lists/* && rm -f /etc/ssh/ssh_host_*
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
D
image nami-test-deploy-fedora <<'D'
FROM registry.fedoraproject.org/fedora:43
RUN dnf install -y --setopt=install_weak_deps=False systemd openssh-server openssl tar gzip iproute polkit && dnf clean all && systemctl enable sshd && rm -f /etc/ssh/ssh_host_*
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
D
image nami-test-deploy-alpine <<'D'
FROM alpine:3.22
RUN apk add --no-cache openssh-server openssl ca-certificates && ssh-keygen -A && rm -f /etc/ssh/ssh_host_* && sed -i "s|^root:[^:]*|root:x|" /etc/shadow
CMD ["sh", "-c", "ssh-keygen -A && exec /usr/sbin/sshd -D -e"]
D
docker network create "$P" >/dev/null || exit 1
start() { # name image args...
  n=$1 i=$2; shift 2
  docker run -d --privileged --network "$P" --network-alias "$n" --hostname "$n" --name "$P-$n" "$@" "$i" >/dev/null || exit 1
}
start desk nami-test-deploy-ubuntu $boot -v "$nami":/new/nami:ro -v "$PWD":/src:ro -v "$index":/i.xz:ro
for s in web1 web2; do start $s nami-test-deploy-ubuntu $boot; done
start db1 nami-test-deploy-debian $boot
start app1 nami-test-deploy-fedora $boot ${OLD_NAMI:+-v "$(realpath "$OLD_NAMI")":/old/nami:ro -v "$PWD":/src:ro}
start edge1 nami-test-deploy-alpine
for s in desk web1 web2 db1 app1; do on $s "timeout 180 sh -c 'until [ -S /run/systemd/private ]; do sleep 0.2; done; systemctl is-system-running --wait'; systemctl reset-failed" >/dev/null 2>&1; done   # (mounts a container can't make)

# The release site on the desk, signed with a key of its own (as tests/self-uninstall-inner.sh's).
docker exec -i "$P-desk" bash -s "$B" "$V" <<'D' >/dev/null 2>&1
set -e
B=$1 v=$2 S=/site rev=0123456789ab
k() { NAMI_ROOT=/keys /new/nami "$@"; }
mkdir -p /keys/nix/var/nami; key=$(k keygen test-1 2>/dev/null | grep '^test-1:')
mkdir -p $S/menu/$rev $S/releases/$v /tmp/nami-$v
cp /i.xz $S/menu/$rev/index-x86_64-linux.json.xz
k catalog sign $S/menu/$rev/index-x86_64-linux.json.xz --key test-1
echo $rev > $S/menu/nixos-unstable
cp /new/nami /tmp/nami-$v/nami; cp /src/install.sh /src/uninstall.sh /src/packaging/setup.sh /tmp/nami-$v/
tar -C /tmp -czf $S/releases/$v/nami-$v-x86_64-linux.tar.gz nami-$v
(cd $S/releases/$v && sha256sum nami-$v-x86_64-linux.tar.gz > SHA256SUMS)
k catalog sign $S/releases/$v/SHA256SUMS --key test-1
echo $v > $S/releases/latest
sed -e "s|@BASE@|$B|g" -e "s|@CHANNEL@|nixos-unstable|g" -e "s|@KEYS@|$key|g" -e "s|@KEY@|$key|g" /src/packaging/install-web.sh > $S/install
echo "$key" > $S/key
systemd-run --quiet --unit=site --working-directory=$S python3 -m http.server 8000
install -m755 /new/nami /usr/local/bin/nami
useradd -m -s /bin/bash ada
su ada -c 'mkdir -p -m700 ~/.ssh && ssh-keygen -q -t ed25519 -N "" -f ~/.ssh/id_ed25519 && git config --global user.name Ada && git config --global user.email ada@example.org && git config --global init.defaultBranch main'
D
check "the release site is up" "on desk 'curl -fsS --retry 30 --retry-delay 1 --retry-all-errors $B/releases/latest | grep -x $V'"

pub=$(docker exec "$P-desk" cat /home/ada/.ssh/id_ed25519.pub)
authorize() { on "$1" "h=\$(getent passwd $2 | cut -d: -f6); mkdir -p \$h/.ssh && echo '$pub' >> \$h/.ssh/authorized_keys && chown -R $2 \$h/.ssh && chmod 700 \$h/.ssh && chmod 600 \$h/.ssh/authorized_keys"; }
# (Without host keys sshd failed at boot, on Debian up to its start limit: hence reset-failed.)
for s in web1 web2 db1 app1; do on $s "ssh-keygen -A >/dev/null; systemctl reset-failed; systemctl restart ssh 2>/dev/null || systemctl restart sshd"; done
authorize web1 root; authorize app1 root; authorize edge1 root
on web2 "useradd -m -s /bin/bash -G sudo ada; echo 'ada ALL=(root) NOPASSWD: ALL' > /etc/sudoers.d/ada; useradd -m -s /bin/bash eve"
authorize web2 ada; authorize web2 eve
on db1 "useradd -m -s /bin/bash -G sudo ada"; authorize db1 ada
on app1 "useradd -m -s /bin/bash -G wheel ada"; authorize app1 ada
# Their addresses and host keys, as a person has them.
{
  for s in web1 app1 edge1; do printf 'Host %s\n  User root\n' $s; done
  printf 'Host nokey\n  HostName web1\n  HostKeyAlias nokey\nHost gone\n  HostName 10.255.255.1\nHost nologin\n  HostName web1\n  HostKeyAlias web1\n  User nobody\nHost asks\n  HostName app1\n  HostKeyAlias app1\n  User ada\nHost eves\n  HostName web2\n  HostKeyAlias web2\n  User eve\n'
} | docker exec -i "$P-desk" su ada -c 'cat > ~/.ssh/config'
for s in web1 web2 db1 app1 edge1; do echo "$s $(on $s "cat /etc/ssh/ssh_host_ed25519_key.pub" | cut -d' ' -f1,2)"; done | docker exec -i "$P-desk" su ada -c 'cat > ~/.ssh/known_hosts'
if [ -n "${OLD_NAMI:-}" ]; then
  on app1 "/src/install.sh /old/nami >/dev/null 2>&1; nami update --from $B/menu/nixos-unstable --trust \$(curl -fsS $B/key) >/dev/null 2>&1; curl -fsS $B/key > /nami/keys/release-keys; chmod 644 /nami/keys/release-keys"
fi

docker exec -i "$P-desk" su ada -c 'mkdir -p ~/nami-config && cd ~/nami-config && git init -q && git remote add origin https://ada:token@git.example.org/ada/nami-config.git && mkdir -p shared web1 web2 db1 app1/etc && tar x' < <(
  t=$(mktemp -d); cd "$t" && mkdir -p shared web1 web2 db1 app1/etc
  cat > shared/system.nami <<'N'
from nixpkgs import jq

system {
	packages {
		jq  // every server
	}
	files {
		/etc/motd `
			This server is deployed from nami-config.
			`
	}
}
N
  cat > shared/web.nami <<'N'
from nixpkgs import busybox

setup web {
	packages {
		./system.nami
		busybox
	}
	services {
		site {
			run "busybox httpd -f -p 8080 -h /etc/site"
			/etc/site/index.html `
				version one
				`
		}
	}
}
N
  for s in web1 web2; do printf 'system %s {\n\tpackages {\n\t\t../shared/web.nami\n\t}\n}\n' $s > $s/system.nami; done
  cat > db1/system.nami <<'N'
system db1 {
	packages {
		../shared/system.nami
	}
	services {
		backup {
			script `
				date > /var/lib/backup/last
				`
			at "daily"
		}
	}
}
N
  cat > app1/system.nami <<'N'
from nixpkgs import hello

system app1 {
	packages {
		../shared/system.nami
		hello
	}
}
N
  echo "from app1's own etc folder" > app1/etc/app.conf
  tar c .; rm -rf "$t"
)
I="NAMI_INSTALL_URL=$B/install"

echo "== nothing committed, nobody there, no nami"
check_fails "a repo without a commit is refused" "desk nami deploy --plan"
commit "Four servers"
check_fails "nami is missing: said for each, and nothing is installed" "desk nami deploy --plan"
check "with the option that installs it" "desk 'nami deploy --plan 2>&1' >$out; said 'web1' && said 'no nami' && said 'install-nami' && ! on web1 test -e /nami"
check_fails "without a terminal it isn't installed either" "desk 'nami deploy app1 db1 web1 web2 --yes </dev/null'"
check "still not" "! on web1 test -e /nami && ! on db1 test -e /nami"
desk "mkdir -p nokey gone nologin asks eves && for d in nokey gone nologin asks eves; do printf 'system {\n}\n' > \$d/system.nami; done"
commit "Servers that can't be deployed to"
start=$(date +%s)
desk "nami deploy --plan nokey gone nologin eves --json" >"$out" 2>/dev/null
took=$(( $(date +%s) - start ))
why() { python3 -c "import json,sys; d=json.load(open('$out')); s=(d.get('error') or d)['servers']; print([x for x in s if x['server']=='$1'][0]['error'])"; }
check "an unknown host key is refused, with how to check it" "why nokey | grep -i 'host key' | grep 'ssh nokey'"
check "a key that isn't accepted, too" "why nologin | grep -i 'permission denied'"
check "a server that doesn't answer is given up in time ($took s)" "why gone | grep -i 'timed out\|unreachable\|no route' && [ $took -lt 60 ]"
check "a login without rights can't" "why eves | grep 'root'"
desk "git rm -rqf nokey gone nologin eves asks && git commit -qm 'Only those that can'"

echo "== the first deploy"
check "db1: an admin without sudo or root can't install nami" "desk '$I nami deploy --plan --install-nami db1 2>&1' >$out; said 'installing it takes root'"
on db1 "curl -fsSL $B/install | sh -s -- --no-app" >/dev/null 2>&1
check_fails "installed on the others when asked for; what nami.lock lacks is resolved" "desk '$I nami deploy --plan --install-nami 2>&1'"
check "nami is there, from the signed installer" "for s in web1 web2 db1 app1; do on \$s 'test -x /nami/bin/nami' || exit 1; done; [ '${OLD_NAMI:-}' = '' ] || on app1 '/nami/bin/nami deploy-server --help'"
check "nami check passes the repo, its set too" "desk nami check ."
check "each nami.lock is written in the repo, to be committed" "desk 'git status --porcelain' >$out; for s in web1 web2 db1 app1; do said \"\$s/nami.lock\" || exit 1; done"
check "no server's config was touched" "for s in web1 web2 db1 app1; do ! on \$s 'test -e /etc/nami-config' || exit 1; done"
check_fails "uncommitted, they aren't deployed" "desk 'nami deploy app1 db1 web1 web2 --yes --json'"
check "and the error says so" "grep -q '\"reason\":\"uncommitted\"' $out"
commit "Locks"
lock() { desk "python3 -c 'import json;d=json.load(open(\"$1/nami.lock\"));print(d[\"packages\"][\"$2\"][\"paths\"], d[\"catalog\"][\"release\"])'"; }
check "web1 and web2 have the same builds, db1 the same jq" "[ \"\$(lock web1 busybox)\" = \"\$(lock web2 busybox)\" ] && [ \"\$(lock web1 jq)\" = \"\$(lock db1 jq)\" ]"
echo "== a first deploy that fails"
on app1 "echo before > /etc/motd"
desk "cp -r app1 /tmp/app1 && printf '\n' >> app1/system.nami && sed -i 's|^}\$|\tservices {\n\t\tbroken {\n\t\t\trun \"/bin/false\"\n\t\t}\n\t}\n}|' app1/system.nami"; commit "app1 fails at once"
check_fails "a server never deployed to, whose change fails" "desk 'nami deploy app1 --yes 2>&1'"
check "is as it was before nami's first change" "said \"how it was before nami's first change\" && on app1 'grep -x before /etc/motd && ! test -e /etc/nami-config && ! test -e /etc/app.conf && ! test -e /etc/systemd/system/broken.service && ! test -e /nami/profiles/default/bin/hello'"
desk "rm -r app1 && cp -r /tmp/app1 app1"; commit "Without it"

echo "== the four"
check "the plan of all four" "desk nami deploy --plan"
check "in one place for servers with the same one" "desk nami deploy --plan >$out; said 'web1, web2' && said '+ busybox' && said 'start site.service'"
check "as data" "desk nami deploy --plan --json >$out; python3 -c \"import json; d=json.load(open('$out')); assert d['changes'] and len(d['hash'])==64 and [s['server'] for s in d['servers']]==['app1','db1','web1','web2'], d; assert d['repo']=='https://git.example.org/ada/nami-config.git', d['repo']; assert all(s['plan']['packages']['add'] for s in d['servers'])\""
check "nothing is changed by a plan" "for s in web1 web2 db1 app1; do ! on \$s 'test -e /etc/nami-config' || exit 1; done"
H=$(python3 -c "import json; print(json.load(open('$out'))['hash'])")
check "applied by its hash, asking nothing" "desk nami deploy --plan-hash $H --why first >$out"
grep -E '✓|→|✗' "$out" | sed 's/^/       /'
web() { on "$1" "curl -fsS -m 3 http://127.0.0.1:8080/"; }
check "both web servers serve it" "web web1 | grep 'version one' && web web2 | grep 'version one'"
check "packages, files and the timer on the others" "on app1 '/nami/profiles/default/bin/hello && grep own /etc/app.conf' && on db1 'grep nami-config /etc/motd && systemctl is-active backup.timer'"
check "the server's history says which commit, and who" "on web1 'nami history --system' >$out; C=\$(desk 'git rev-parse HEAD' | cut -c1-12); said \"by ada · deployed nami-config at \$C\" && said first"
check "nami why, too" "on web1 'nami why jq --system' | grep 'deployed nami-config at'"
check "and no password from the repo's address" "! on web1 'grep -r token /nami/state/deploy/current.json'"
check "no apply changed nami.lock" "for s in web1 web2 db1 app1; do [ \"\$(on \$s 'sha256sum < /etc/nami/nami.lock')\" = \"\$(desk \"sha256sum < \$s/nami.lock\")\" ] || exit 1; done"
check "a second deploy has nothing to do" "desk nami deploy app1 db1 web1 web2 --yes >$out; said 'Nothing to change'"
check_fails "--yes for every computer, unnamed, is refused" "desk 'nami deploy --yes 2>&1'"
check "said" "said \"--yes needs the servers' names\""
check "status: each at the commit" "desk nami deploy status >$out; [ \$(grep -c '✓' $out) = 4 ]"
check "the daily update leaves its packages alone" "on web1 'NAMI_OS_UPDATE_FRESH=1 nami os-update' | grep 'as nami deploy put them'"

echo "== a group, and a plan that no longer matches"
desk "sed -i 's/version one/version two/' shared/web.nami"
check_fails "uncommitted changes are refused" "desk 'nami deploy web --yes'"
check "--dirty deploys them, and the history says so" "desk nami deploy web --yes --dirty && on web1 'nami history --system' | grep 'with uncommitted changes' && web web2 | grep 'version two'"
commit "Version two"
check "the same files, committed: recorded, nothing restarted" "p=\$(on web1 'systemctl show -p MainPID --value site'); desk nami deploy web --yes && [ \"\$(on web1 'systemctl show -p MainPID --value site')\" = \"\$p\" ] && desk nami deploy status web1 --json | grep '\"dirty\":false'"
desk "sed -i 's/version two/version three/' shared/web.nami"; commit "Version three"
H=$(desk nami deploy web --plan --json | python3 -c 'import json,sys; print(json.load(sys.stdin)["hash"])')
check "web is web1 and web2" "desk nami deploy web --plan >$out; said 'web1, web2' && ! said db1 2>/dev/null"
on web2 "nami install --system hello" >/dev/null 2>&1
check_fails "web2 changed since the plan: its hash is refused" "desk 'nami deploy web --plan-hash $H --json 2>/dev/null'"
check "which server, as data" "grep -q '\"reason\":\"plan_changed\"' $out && grep -q 'web2 itself changed' $out"
check "and neither was changed" "web web1 | grep 'version two' && web web2 | grep 'version two'"
check "a server refuses a plan that isn't its own any more" "T=\$(on web2 'cat /nami/state/deploy/current.json' | python3 -c 'import json,sys; print(json.load(sys.stdin)[\"origin\"][\"tree\"])'); printf '{\"tree\":\"%s\",\"plan_hash\":\"%064d\",\"origin\":{\"repo\":\"x\",\"commit\":\"x\",\"server\":\"web2\",\"tree\":\"%s\"},\"by\":{},\"contact_seconds\":5}' \$T 0 \$T | docker exec -i $P-web2 nami deploy-server apply >$out; id=\$(grep -o '\"id\":\"[0-9a-f]*' $out | cut -d'\"' -f4); echo \"{\\\"id\\\":\\\"\$id\\\",\\\"from\\\":\\\"applying\\\",\\\"seconds\\\":50}\" | docker exec -i $P-web2 nami deploy-server wait | tee $out; said '\"phase\":\"failed\"' && said plan_changed && web web2 | grep 'version two'"
check "status says what was changed there" "desk nami deploy status web >$out; said 'is in use, made by' && said 'system.nami was changed'"
check "deployed anew, web2 is as the repo says" "desk nami deploy web --yes && web web2 | grep 'version three' && ! on web2 'test -e /nami/profiles/default/bin/hello'"

echo "== a rollout that fails part way"
desk "sed -i 's/^\t\thello$/&\n\t\ttree/; s/^from nixpkgs import hello/&\nfrom nixpkgs import tree/' app1/system.nami && sed -i 's|^\tservices {|\tservices {\n\t\tbroken {\n\t\t\trun \"/bin/false\"\n\t\t}|' db1/system.nami && sed -i 's/version three/version four/' shared/web.nami"
commit "db1 gets a service that fails"
desk "nami deploy --plan" >"$out" 2>&1   # (app1's nami.lock lacks tree)
commit "app1's lock"
check_fails "it stops" "desk 'nami deploy app1 db1 web1 web2 --one-by-one --yes 2>&1'" 
sed 's/^/       /' "$out" | tail -n 14
check "saying who has it, who went back and who wasn't started" "said 'broken.service failed' && grep -E '^Have [0-9a-f]{12}: app1$' $out && grep -x 'Went back: db1' $out && grep -x 'Not started: web1, web2' $out"
check "app1 has it" "on app1 'test -x /nami/profiles/default/bin/tree'"
check "db1 is as it was, its files too" "! on db1 'test -e /etc/systemd/system/broken.service' && ! on db1 'grep -r broken /etc/nami-config' && on db1 'systemctl is-active backup.timer'"
check "web1 and web2 weren't touched" "web web1 | grep 'version three' && web web2 | grep 'version three'"
check_fails "as data, by result" "desk 'nami deploy app1 db1 web1 web2 --one-by-one --yes --json 2>/dev/null'"
check "deploy_stopped, with each server" "python3 -c \"import json; e=json.load(open('$out'))['error']; assert e['reason']=='deploy_stopped', e; r={s['server']: s['result'] for s in e['servers']}; assert r=={'app1':'unchanged','db1':'went_back','web1':'not_started','web2':'not_started'}, r\""
check_fails "--keep-going does the others" "desk 'nami deploy app1 db1 web1 web2 --keep-going --yes 2>&1'"
check "web1 and web2 have it, db1 went back" "web web1 | grep 'version four' && web web2 | grep 'version four' && said 'Went back: db1'"
desk "git checkout -q HEAD~2 -- db1/system.nami"; commit "Without it"
check_fails "a plain nami deploy needs a terminal to ask on" "desk 'nami deploy </dev/null 2>&1'"
check "saying which computers it's for" "said 'for this plan of db1'"
H=$(desk nami deploy --plan --json 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin)["hash"])')
check "fixed, all have it: every computer, by the hash of that very plan" "desk nami deploy --plan-hash $H"

echo "== contact lost: sshd"
sshd() { printf '\tfiles {\n\t\t/etc/ssh/sshd_config.d/10-test.conf {\n\t\t\tcontent `\n\t\t\t\t%s\n\t\t\t\t`\n\t\t\trestarts {\n\t\t\t\t"ssh.service"\n\t\t\t}\n\t\t}\n\t}\n'  "$1"; }
with_sshd() { sshd "$1" > /tmp/$P.part; docker cp -q /tmp/$P.part "$P-desk":/tmp/part 2>/dev/null || docker cp /tmp/$P.part "$P-desk":/tmp/part; rm -f /tmp/$P.part; docker exec "$P-desk" chmod 644 /tmp/part; desk "cp /tmp/web1/system.nami web1/ && sed -i '\$d' web1/system.nami && cat /tmp/part >> web1/system.nami && echo '}' >> web1/system.nami"; }
G=$(on web1 "readlink /nami/profiles/default")
desk "cp -r web1 /tmp/web1"   # as it is before these
with_sshd "AllowUsers nobody"; commit "sshd lets nobody in"
check_fails "a change that lets nobody in fails" "desk 'NAMI_DEPLOY_CONTACT_SECONDS=12 nami deploy web1 --yes 2>&1'"
sed 's/^/       /' "$out" | tail -n 9
check "as contact lost" "said \"doesn't take a new connection\" && said 'web1 went back'"
check "web1 went back by itself: its change, its file, its sshd" "[ \"\$(on web1 'readlink /nami/profiles/default')\" = '$G' ] && ! on web1 'test -e /etc/ssh/sshd_config.d/10-test.conf' && desk ssh web1 true"
with_sshd "ThisIsNoOption yes"; commit "sshd doesn't start"
check_fails "a change sshd doesn't start with fails" "desk 'NAMI_DEPLOY_CONTACT_SECONDS=12 nami deploy web1 --yes 2>&1'"
check "it went back, and sshd runs again" "said 'web1 went back' && on web1 'systemctl is-active ssh.service || systemctl is-active ssh.socket' && desk ssh web1 true"

echo "== contact lost: a firewall"
desk "cp /tmp/web1/system.nami web1/"; commit "sshd as it was"
desk "python3 - <<'Y'
p='web1/system.nami'; s=open(p).read()
s='from nixpkgs import nftables\n\n'+s.replace('../shared/web.nami\n','../shared/web.nami\n\t\tnftables\n',1).rstrip()[:-1]+'''\tservices {
\t\tfirewall {
\t\t\tscript \`
\t\t\t\tnft add table inet t
\t\t\t\tnft add chain inet t in '{ type filter hook input priority 0 ; }'
\t\t\t\tnft add rule inet t in tcp dport 22 drop
\t\t\t\t\`
\t\t\tuser \"root\"
\t\t\tsystemd {
\t\t\t\tService {
\t\t\t\t\tType \"oneshot\"
\t\t\t\t\tRemainAfterExit true
\t\t\t\t\tExecStopPost \"/nami/profiles/default/bin/nft delete table inet t\"
\t\t\t\t}
\t\t\t}
\t\t}
\t}
}
'''
open(p,'w').write(s)
Y"
commit "A firewall that drops ssh"; desk "nami deploy web1 --plan" >/dev/null 2>&1; commit "Its lock"
check_fails "a firewall that keeps everyone out, the connection in use too" "desk 'NAMI_DEPLOY_CONTACT_SECONDS=15 nami deploy web1 --yes 2>&1'" 
sed 's/^/       /' "$out" | tail -n 9
check "web1 went back, and the deployer heard of it" "said 'web1 went back' && desk ssh web1 true && ! on web1 'test -e /etc/systemd/system/firewall.service'"

# An ssh in front of the real one that makes no new connection.
docker exec -i "$P-desk" su ada -c 'mkdir -p /tmp/shut && cat > /tmp/shut/ssh && chmod +x /tmp/shut/ssh' <<'D'
#!/bin/sh
case "$*" in *"deploy-server confirm"*|*ControlMaster=no*"deploy-server hello"*) echo "Connection timed out" >&2; exit 255 ;; esac
exec /usr/bin/ssh "$@"
D
desk "cp /tmp/web1/* web1/ && sed -i 's/version four/version four b/' shared/web.nami"; commit "Version four b"
check_fails "a server that went back and still takes no new connection" "desk 'PATH=/tmp/shut:\$PATH NAMI_DEPLOY_CONTACT_SECONDS=8 nami deploy web1 --yes 2>&1'"
check "isn't said to be as before" "said \"still doesn't take a new connection\" && said \"Couldn't go back all the way: web1\""
desk "sed -i 's/version four b/version four/' shared/web.nami"; commit "Version four again"

# One that ends without reading what it's given, which is more than a pipe holds: a signal tells nami.
docker exec -i "$P-desk" su ada -c 'mkdir -p /tmp/deaf && cat > /tmp/deaf/ssh && chmod +x /tmp/deaf/ssh' <<'D'
#!/bin/sh
case "$*" in *"deploy-server receive"*) echo "Connection reset by peer" >&2; exit 255 ;; esac
exec /usr/bin/ssh "$@"
D
desk "mkdir web1/big && head -c 400000 /dev/urandom > web1/big/data && sed -i '\$d' web1/system.nami && printf '\tfiles {\n\t\t/etc/big {\n\t\t\tsource \"./big\"\n\t\t}\n\t}\n}\n' >> web1/system.nami"; commit "A larger file"
check_fails "an ssh that ends before it has read the files" "desk 'PATH=/tmp/deaf:\$PATH nami deploy web1 --plan 2>&1'"
check "doesn't end nami, which says why, and of which server" "said 'Connection reset by peer' && said 'web1' && desk 'PATH=/tmp/deaf:\$PATH nami deploy web1 --plan >/dev/null 2>&1; [ \$? = 1 ]'"
check "a reader that ends first still ends nami quietly" "desk 'nami search a 2>&1 | head -1 >/dev/null; nami deploy --help 2>&1 | head -1' >$out && ! grep -i 'broken pipe\|panicked' $out"
desk "rm -rf web1/* && cp /tmp/web1/* web1/"; commit "Without it"

echo "== the deployer dies, the server's process dies"
# The deploy of web1 begun after before_it: until it's in <phase>, for at most <seconds>; with <version>,
# until web1 serves that while it's in it.
before_it() { had=$(on web1 'ls /nami/state/deploy/jobs' | tr '\n' ' '); }
it_is() { docker exec -i "$P-web1" sh -s -- "$had" "$@" <<'D'
for i in $(seq "$3"); do
  for j in $(ls /nami/state/deploy/jobs); do
    case " $1 " in *" $j "*) continue ;; esac
    grep -q "\"phase\": \"$2\"" "/nami/state/deploy/jobs/$j/state.json" 2>/dev/null || continue
    [ -z "${4:-}" ] || curl -fsS -m 3 http://127.0.0.1:8080/ | grep -x "$4" || continue
    exit 0
  done
  sleep 1
done
cat /nami/state/deploy/jobs/*/state.json; exit 1
D
}
# An ssh in front of the real one: as the deployer goes to say it reached web1, it's killed instead.
docker exec -i "$P-desk" su ada -c 'mkdir -p /tmp/dying && cat > /tmp/dying/ssh && chmod +x /tmp/dying/ssh' <<'D'
#!/bin/sh
case "$*" in *"deploy-server confirm"*) kill -9 "$(cat /tmp/deploy.pid)"; exit 255 ;; esac
exec /usr/bin/ssh "$@"
D
desk "cp /tmp/web1/* web1/ && sed -i 's/version four/version five/' shared/web.nami"; commit "Version five"
before_it
docker exec -d "$P-desk" su ada -c "cd ~/nami-config && echo \$\$ > /tmp/deploy.pid && PATH=/tmp/dying:\$PATH NAMI_DEPLOY_CONTACT_SECONDS=60 exec nami deploy web1 --yes >/tmp/deploy.out 2>&1"
check "the change is made without the deployer" "it_is waiting 120 'version five'"
check "until it's settled another is refused, with how long that takes" "! desk 'nami deploy web1 --yes 2>&1' >$out; said 'another deploy is being made' && grep -q 'goes back by itself in [0-9]* s' $out"
check "and goes back without it" "it_is went_back 120 && web web1 | grep -x 'version four' && desk nami deploy web1 --plan"
check "status: the commit before" "desk nami deploy status web1 >$out; said 'behind'"
before_it
docker exec -d "$P-desk" su ada -c "cd ~/nami-config && echo \$\$ > /tmp/deploy.pid && PATH=/tmp/dying:\$PATH NAMI_DEPLOY_CONTACT_SECONDS=300 exec nami deploy web1 --yes >/tmp/deploy.out 2>&1"
check "made again, it waits" "it_is waiting 120 'version five'"
check "the server's own process killed: nami's daemon goes back as it starts" "on web1 \"systemctl kill -s KILL 'nami-deploy-*'\"; web web1 | grep -x 'version five' && on web1 'systemctl restart nami-daemon' && it_is went_back 120 && web web1 | grep -x 'version four'"
check "and web1 can be deployed to again" "desk nami deploy web --yes && web web1 | grep 'version five'"

echo "== what's sent: a pinned remote set, a package folder, a file git's filter sealed"
desk "git init -q --bare /home/ada/os.git && git clone -q /home/ada/os.git /tmp/os 2>/dev/null; cd /tmp/os && printf 'from nixpkgs import file\n\nsetup base {\n\tpackages {\n\t\tfile\n\t}\n}\n' > base.nami && git add -A && git commit -qm base && git push -q origin HEAD:main"
desk "mkdir -p packages/greet && printf 'package greet {\n\tversion 1.0\n\tinstall \`\n\t\tmkdir -p \$out/bin; printf \"#!/bin/sh\\\\necho greetings\\\\n\" > \$out/bin/greet; chmod +x \$out/bin/greet\n\t\t\`\n}\n' > packages/greet/package.nami"
desk "printf 'from ./packages import greet\n\n' | sed 's|./packages|../packages|' | cat - shared/web.nami > /tmp/w && sed -i 's|^\t\tbusybox$|&\n\t\tgreet|' /tmp/w && cp /tmp/w shared/web.nami && sed -i 's|^\t\tjq |\t\tgit+file:///home/ada/os.git#base.nami\n&|' shared/system.nami"
commit "A remote set and a package of our own"
desk "nami deploy --plan" >"$out" 2>&1
check "the set is pinned in nami.lock, here" "desk 'grep -A3 os.git web1/nami.lock' && commit 'Their locks'"
check "deployed: the servers never reach the set's repo" "desk nami deploy app1 db1 web1 web2 --yes && for s in web1 web2; do on \$s '/nami/profiles/default/bin/file --version && /nami/profiles/default/bin/greet && ! test -e /home/ada/os.git' || exit 1; done"
check "the package folder is the same build on both" "[ \"\$(on web1 'readlink -f /nami/profiles/default/bin/greet')\" = \"\$(on web2 'readlink -f /nami/profiles/default/bin/greet')\" ]"
desk "cp web2/nami.lock /tmp/web2.lock; git rm -q web2/nami.lock"; commit "web2 without its lock"
check "a server without a lock gets the others' builds: the same lock again" "desk nami deploy web2 --plan; desk cmp web2/nami.lock /tmp/web2.lock"
commit "Again"

echo "== drift, and an undo"
on web2 "echo 'a hand edit' > /etc/motd; systemctl stop site; systemctl reset-failed; systemd-run --quiet --unit=oops false; true"
check "status shows a file changed by hand, and a failed unit" "on web2 'for i in \$(seq 30); do systemctl is-failed -q oops && exit 0; sleep 1; done; exit 1' && desk nami deploy status web >$out; said '/etc/motd was changed by hand' && said 'oops.service failed'"
check "as data" "desk nami deploy status web --json >$out; python3 -c \"import json; s={x['server']:x for x in json.load(open('$out'))['servers']}; assert s['web1']['drift']==[] and s['web1']['current'] is True and s['web1']['reachable'], s['web1']; assert any('/etc/motd' in d for d in s['web2']['drift']), s['web2']; assert s['web2']['failed_units']==['oops.service']; assert s['web1']['deployed']['by']['person']=='ada'\""
on web2 "systemctl reset-failed; systemctl start site"
check "a deploy puts it back" "desk nami deploy web2 --yes && on web2 'grep nami-config /etc/motd'"
check "an undo on one server" "on web2 'test -e /nami/profiles/default/bin/greet' && desk \"ssh web2 'sudo nami undo --system'\" && ! on web2 'test -e /nami/profiles/default/bin/greet'"
check "its sets went back with it" "! on web2 'grep greet /etc/nami-config/shared/web.nami' && on web2 'grep busybox /etc/nami-config/shared/web.nami'"
check "status says so, for that server" "desk nami deploy status web >$out; said 'went back to change' && grep -q '^✓ web1' $out"
check "deployed again" "desk nami deploy web2 --yes && on web2 'test -e /nami/profiles/default/bin/greet'"

echo "== secrets"
desk "sed -i 's|^\tservices {|\tfiles {\n\t\t/etc/backup.env {\n\t\t\tcontent secret \"PASSWORD=hunter2\"\n\t\t\tmode \"0640\"\n\t\t}\n\t}\n\tservices {|' db1/system.nami && nami secret key" >/dev/null 2>&1
commit "A secret, not sealed"
check_fails "one that isn't sealed isn't sent" "desk 'nami deploy db1 --yes 2>&1'"
check "said by its place" "said \"isn't sealed\" && ! on db1 'grep -rq hunter2 /etc /nami/state 2>/dev/null'"
desk "nami secret seal" >/dev/null 2>&1; commit "Sealed for ada"
check_fails "a server that can't open it refuses, before anything is changed" "desk 'nami deploy db1 --yes 2>&1'"
check "with the command that lets it" "said 'nami secret allow db1 age1'"
sed 's/^/       /' "$out" | grep allow
A=$(grep -o 'nami secret allow db1 age1[0-9a-z]*' "$out" | head -1)
check "allowed, committed, deployed" "desk '$A' && commit 'db1 can open it' && desk nami deploy db1 --yes"
check "the file is there, for root alone, with its mode" "on db1 'grep -x PASSWORD=hunter2 /etc/backup.env && [ \"\$(stat -c \"%a %U\" /etc/backup.env)\" = \"640 root\" ]'"
check "never in the store, a log or a plan" "! on db1 'grep -rlq hunter2 /nix/store /nami/state /nami/cache /nami/profiles /etc/nami-config' && ! desk 'nami deploy db1 --plan --json 2>&1' | grep hunter2"
check "sealed again for someone else, it isn't written again" "desk 'nami secret allow eve \$(ssh-keygen -q -t ed25519 -N \"\" -f /tmp/eve >/dev/null; cut -d\" \" -f1,2 /tmp/eve.pub | tr \" \" \"_\" >/dev/null; echo /tmp/eve.pub)' && commit 'eve too' && desk nami deploy db1 --plan --json | python3 -c 'import json,sys; s=json.load(sys.stdin)[\"servers\"][0]; assert s[\"plan\"][\"files\"]==[], s[\"plan\"][\"files\"]'"
desk nami deploy db1 --yes >/dev/null 2>&1
# A file of db1's etc/ folder, as nami sets a repo's git up: sealed going in, plain in the checkout.
desk "git config filter.nami-secrets.clean 'nami secret clean -- %f' && git config filter.nami-secrets.smudge 'nami secret smudge -- %f' && git config filter.nami-secrets.required true && echo '**/etc/** filter=nami-secrets' >> .git/info/attributes && mkdir -p db1/etc/app && printf 'user = ada\npassword = correct-horse-battery\n' > db1/etc/app/app.ini"; commit "A settings file with a password"
check "it's sealed in git, and sent so" "desk 'git show HEAD:db1/etc/app/app.ini' >$out; said 'nami-sealed:' && ! grep -q correct-horse $out && desk nami deploy db1 --yes"
check "and opened by db1 alone, as it's written" "on db1 'grep -x \"password = correct-horse-battery\" /etc/app/app.ini && [ \"\$(stat -c %a /etc/app/app.ini)\" = 600 ] && ! grep -rlq correct-horse /nix/store /nami /etc/nami-config'"

echo "== agents, rights, and names"
desk "sed -i 's/version five/version six/' shared/web.nami"; commit "Version six"
check "an agent may plan" "desk 'NAMI_AGENT=test nami deploy web --plan' >$out; said 'an agent may not change system.nami'"
check_fails "and may not deploy" "desk 'NAMI_AGENT=test nami deploy web --yes --json 2>/dev/null'"
check "needs_person, with what the person runs" "grep -q needs_person $out && grep -q 'plan-hash' $out && web web1 | grep 'version five'"
for s in web1 web2; do desk "printf 'agents {\n\tallow {\n\t\tinstall\n\t\tremove\n\t\tsettings\n\t\tfiles\n\t\tservices\n\t\tsystem\n\t}\n\tsources {\n\t\tnixpkgs\n\t}\n}\n' > $s/agents.nami"; done; commit "Agents may"
check_fails "its own commit doesn't let it" "desk 'NAMI_AGENT=test nami deploy web --yes'"
check "a person deploys the rules" "desk nami deploy web --yes && web web1 | grep 'version six'"
desk "sed -i 's/version six/version seven/' shared/web.nami"; commit "Version seven"
check "then the agent may, and the history says it was" "desk 'NAMI_AGENT=test NAMI_WHY=asked nami deploy web --yes' && on web1 'nami history --system' | grep 'by test · deployed'"
desk "mkdir -p asks && printf 'system {\n}\n' > asks/system.nami"; commit "An admin polkit asks"
check_fails "an admin whom polkit asks for a password can't" "desk 'nami deploy asks --yes 2>&1'"
check "said, with the sudoers line that lets it" "said 'NOPASSWD: /nami/bin/nami deploy-server'"
check "which does" "on app1 'dnf install -y -q sudo >/dev/null 2>&1; echo \"ada ALL=(root) NOPASSWD: /nami/bin/nami deploy-server *\" > /etc/sudoers.d/nami-deploy' && desk 'nami deploy asks --plan 2>&1' >$out; ! said NOPASSWD 2>/dev/null"
desk "git rm -rqf asks; git commit -qm 'Without it'; mkdir -p ./-oProxyCommand=touch\\ pwned && printf 'system {\n}\n' > ./-oProxyCommand=touch\\ pwned/system.nami"; commit "A folder ssh would read as an option"
check_fails "a folder named as an ssh option is refused" "desk 'nami deploy --plan 2>&1'"
check "said, and never run" "said \"can't be a server\" && ! desk 'test -e pwned' && ! desk 'test -e ~/pwned'"
desk "git rm -rqf -- './-oProxyCommand=touch pwned'; git commit -qm 'Without that'"

echo "== a server without systemd"
desk "mkdir -p edge1 && cp app1/system.nami edge1/ && sed -i 's/system app1/system edge1/; /tree$/d' edge1/system.nami && sed -i 's|^}\$|\tservices {\n\t\tnever {\n\t\t\trun \"/bin/true\"\n\t\t}\n\t}\n}|' edge1/system.nami"; commit "edge1"
desk "$I nami deploy edge1 --plan --install-nami" >"$out" 2>&1; commit "Its lock"
check "Alpine: packages and files; services are left out, and said" "desk nami deploy edge1 --yes >$out 2>&1 && on edge1 '/nami/profiles/default/bin/hello && grep nami-config /etc/motd' && said 'leaving out the services (never)'"
check "with app1's builds" "[ \"\$(lock edge1 hello)\" = \"\$(lock app1 hello)\" ]"
check "its status" "desk nami deploy status edge1 | grep '✓ edge1'"

echo "== another ssh configuration"
desk "mv ~/.ssh/config /tmp/ssh-config"
check "--ssh-config" "desk nami deploy status web2 --ssh-config /tmp/ssh-config >$out; said '✓ web2'"
desk "mv /tmp/ssh-config ~/.ssh/config"

echo "== newer packages"
check "--upgrade writes the locks, and deploys nothing" "desk nami deploy web --upgrade >$out && said 'newest version'"
echo
[ "$fails" -eq 0 ] && echo PASS || { echo "$fails FAILED"; exit 1; }
