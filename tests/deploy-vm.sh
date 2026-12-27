#!/usr/bin/env bash
# `nami deploy` on two virtual machines with a kernel of their own: web1 (Ubuntu 24.04, its firewall
# ufw) and db1 (Debian 12, nftables), from the distributions' own cloud images, 2 GB each. It covers
# what containers can't (tests/deploy.sh has the rest): a power cut as a change is being made, before
# it's confirmed and after; ufw, nftables and netplan changes that cut ssh off; a full disk; a slow
# link; a server that's off. The deployer runs in a container with a home of its own, and reaches the
# machines at ports on 127.0.0.1; nothing else can.
# usage: tests/deploy-vm.sh <index.json.xz> <folder with ubuntu.img and debian.img>
#   (the images: https://cloud-images.ubuntu.com/releases/noble/release/ubuntu-24.04-server-cloudimg-amd64.img and
#    https://cloud.debian.org/images/cloud/bookworm/latest/debian-12-genericcloud-amd64.qcow2, their checksums checked)
#   NAMI=<binary>, default target/release/nami; WORK=<folder on a disk>, default ~/.cache/nami-deploy-vm; KEEP=1 leaves it all up
# Needs KVM, qemu, python3 and 6 GB of free memory. nami tests/... run in `nami run` have the programs.
set -u
cd "$(dirname "$0")/.."
PATH="$PWD/tests/lib:$PATH"   # docker, or rootless podman where there is none
index=$(realpath "${1:?index}") images=$(realpath "${2:?images}")
nami=$(realpath "${NAMI:-target/release/nami}")
work=${WORK:-$HOME/.cache/nami-deploy-vm}/run-$$
free=$(awk '/MemAvailable/ { print int($2 / 1048576) }' /proc/meminfo)
[ "$free" -ge 6 ] || { echo "only $free GB of memory is free; two machines need 6"; exit 1; }
mkdir -p "$work/seed/web1" "$work/seed/db1"
P=nami-deploy-vm-$$ V=9.9.8
port=$((20000 + $$ % 10000)) web1_port=$((port + 1)) db1_port=$((port + 2))
B=http://10.0.2.2:$port   # the desk's web server, as the machines see it
echo "$P: ports $port to $db1_port on 127.0.0.1, $free GB free"

fails=0
out=$work/out
ok() { echo "  ok   $1"; }
bad() { echo "  FAIL $1"; fails=$((fails + 1)); }
check() { if (eval "$2") >"$out.log" 2>&1; then ok "$1"; else bad "$1"; { cat "$out.log"; echo "--- before:"; cat "$out"; } | cut -c1-400 | tail -n 24 | sed 's/^/       /'; fi; }
check_fails() { if (eval "$2") >"$out" 2>&1; then bad "$1 (succeeded!)"; sed 's/^/       /' "$out" | tail -n 12; else ok "$1"; fi; }
said() { grep -qF -- "$1" "$out" || { echo "--- not said: $1"; cat "$out"; return 1; }; }
show() { grep -E '^(✓|✗|⚠|→|error|Have|Went|Not|  The)' "$out" | cut -c1-260 | sed 's/^/       /'; }
desk() { docker exec "$P-desk" su ada -c "cd ~/nami-config && $*"; }
commit() { desk "git add -A && git commit -qm $(printf %q "$1")"; }
# A machine over ssh, for looking: with no nami deploy in it.
on() { h=$1; shift; docker exec "$P-desk" su ada -c "timeout 60 ssh -o ConnectTimeout=8 $h $(printf %q "$*")"; }
# (A reset takes the machine's memory, not what it gave its disk: cache=unsafe spares this computer's.)
# qemu's own console: works whatever the machine's network is.
monitor() { python3 -c 'import socket,sys,time
s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.settimeout(5); s.recv(4096); s.sendall((sys.argv[2]+"\n").encode()); time.sleep(0.3); print(s.recv(65536).decode())' "$work/$1.sock" "$2"; }
up() { # name port memory
  nohup qemu-system-x86_64 -name "$P-$1" -machine q35,accel=kvm -cpu host -smp 2 -m 2G -display none \
    -drive file="$work/$1.qcow2",if=virtio,cache=unsafe -smbios "type=1,serial=ds=nocloud-net;s=$B/seed/$1/" \
    -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$2-:22" -device virtio-rng-pci \
    -serial "file:$work/$1.console" -monitor "unix:$work/$1.sock,server,nowait" -pidfile "$work/$1.pid" >"$work/$1.qemu" 2>&1 &
}
port_of() { [ "$1" = web1 ] && echo "$web1_port" || echo "$db1_port"; }
wait_ssh() { for _ in $(seq "${2:-90}"); do on "$1" true >/dev/null 2>&1 && return 0; sleep 2; done; return 1; }
power_cut() { monitor "$1" system_reset >/dev/null; }
off() { kill "$(cat "$work/$1.pid")" 2>/dev/null; while kill -0 "$(cat "$work/$1.pid" 2>/dev/null || echo 999999999)" 2>/dev/null; do sleep 0.5; done; }
clean_up() {
  [ -z "${KEEP:-}" ] || { echo "kept: $work, $P-desk"; return; }
  for m in web1 db1; do [ ! -f "$work/$m.pid" ] || off $m; done
  docker rm -f -t 0 "$P-desk" >/dev/null 2>&1
  rm -rf "$work"
}
trap clean_up EXIT
trap 'exit 1' INT TERM

echo "== a desk, and two machines"
docker image inspect nami-test-deploy-ubuntu >/dev/null 2>&1 || docker build -q -t nami-test-deploy-ubuntu - >/dev/null <<'D'
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends systemd systemd-sysv dbus openssh-server openssh-client sudo git python3 curl openssl ca-certificates iproute2 xz-utils \
 && apt-get clean && rm -rf /var/lib/apt/lists/* && rm -f /etc/ssh/ssh_host_*
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
D
docker run -d --network host --name "$P-desk" -v "$nami":/new/nami:ro -v "$PWD":/src:ro -v "$index":/i.xz:ro -v "$work/seed":/seed nami-test-deploy-ubuntu sleep infinity >/dev/null || exit 1
docker exec -i "$P-desk" bash -s "$B" "$V" "$port" "$web1_port" "$db1_port" <<'D' >"$out" 2>&1 || { cat "$out"; exit 1; }
set -e
B=$1 v=$2 port=$3 S=/site rev=0123456789ab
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
ln -s /seed $S/seed
install -m755 /new/nami /usr/local/bin/nami
useradd -m -s /bin/bash ada
su ada -c 'mkdir -p -m700 ~/.ssh && ssh-keygen -q -t ed25519 -N "" -f ~/.ssh/id_ed25519 && git config --global user.name Ada && git config --global user.email ada@example.org && git config --global init.defaultBranch main'
pub=$(cat /home/ada/.ssh/id_ed25519.pub)
: > /tmp/known
for m in web1 db1; do
  ssh-keygen -q -t ed25519 -N "" -C $m -f /tmp/$m
  [ $m = web1 ] && at=$4 || at=$5
  echo "[127.0.0.1]:$at $(cut -d' ' -f1,2 /tmp/$m.pub)" >> /tmp/known
  printf 'Host %s\n  HostName 127.0.0.1\n  Port %s\n  User %s\n' $m $at $([ $m = web1 ] && echo root || echo ada) >> /tmp/config
  echo "instance-id: $m" > /seed/$m/meta-data; echo "local-hostname: $m" >> /seed/$m/meta-data; : > /seed/$m/vendor-data
  {
    echo '#cloud-config'
    echo 'disable_root: false'
    echo 'ssh_deletekeys: true'
    echo 'ssh_keys:'
    echo '  ed25519_private: |'; sed 's/^/    /' /tmp/$m
    echo "  ed25519_public: $(cat /tmp/$m.pub)"
    echo 'users:'
    echo "  - name: root"; echo "    ssh_authorized_keys: ['$pub']"
    echo "  - name: ada"; echo "    groups: sudo"; echo "    shell: /bin/bash"; echo "    sudo: 'ALL=(root) NOPASSWD: ALL'"; echo "    ssh_authorized_keys: ['$pub']"
    echo 'runcmd:'
    if [ $m = web1 ]; then
      echo '  - ufw allow 22/tcp'; echo '  - ufw allow 8080/tcp'; echo '  - ufw --force enable'
    else
      echo '  - apt-get update'; echo '  - apt-get install -y nftables curl'
      printf "  - |\n    cat > /etc/nftables.conf <<'N'\n    #!/usr/sbin/nft -f\n    flush ruleset\n    table inet filter {\n      chain input {\n        type filter hook input priority 0; policy drop;\n        ct state established,related accept\n        iif lo accept\n        tcp dport 22 accept\n        icmp type echo-request accept\n      }\n    }\n    N\n"
      echo '  - systemctl enable --now nftables'; echo '  - systemctl restart nftables'
    fi
    echo '  - touch /var/lib/seeded'
  } > /seed/$m/user-data
done
install -o ada -m600 /tmp/config /home/ada/.ssh/config; install -o ada -m600 /tmp/known /home/ada/.ssh/known_hosts
chmod -R a+rX /seed
mkdir -p /tmp/dying; printf '#!/bin/sh\ncase "$*" in *"deploy-server confirm"*) kill -9 "$(cat /tmp/deploy.pid)"; exit 255 ;; esac\nexec /usr/bin/ssh "$@"\n' > /tmp/dying/ssh; chmod 755 /tmp/dying/ssh
D
docker exec -d "$P-desk" sh -c "cd /site && exec python3 -m http.server $port --bind 127.0.0.1"
for m in web1 db1; do
  [ $m = web1 ] && i=ubuntu || i=debian
  qemu-img create -q -f qcow2 -b "$images/$i.img" -F qcow2 "$work/$m.qcow2" 6G || exit 1
  up $m "$(port_of $m)"
done
for m in web1 db1; do
  check "$m is up, by its own kernel" "wait_ssh $m 300 && for _ in \$(seq 300); do on $m 'test -e /var/lib/seeded' && break; sleep 2; done; on $m 'test -e /var/lib/seeded'"
  on $m '. /etc/os-release; echo "$PRETTY_NAME, Linux $(uname -r), $(free -m | awk "/Mem/ {print \$2}") MB, $(systemd-detect-virt), $(id -un)"' 2>/dev/null | sed 's/^/       /'
done
check "web1's firewall is ufw's, db1's nftables', both on" "on web1 'ufw status' | grep 'Status: active' && on db1 'sudo nft list ruleset' | grep 'policy drop'"

docker exec -i "$P-desk" su ada -c 'mkdir -p ~/nami-config/web1 ~/nami-config/db1 ~/nami-config/shared && cd ~/nami-config && git init -q && cat > shared/system.nami && for m in web1 db1; do printf "system %s {\n\tpackages {\n\t\t../shared/system.nami\n\t}\n}\n" $m > $m/system.nami; done' <<'N'
from nixpkgs import busybox

system {
	packages {
		busybox
	}
	services {
		site {
			run "busybox httpd -f -p 8080 -h /etc/site"
			/etc/site/index.html `
				version 1
				`
		}
	}
}
N
web() { on "$1" "curl -fsS -m 5 http://127.0.0.1:8080/"; }
version() { desk "sed -i 's/version [0-9]*/version $1/' shared/system.nami"; commit "Version $1"; }
both="web1 db1"
# Until <machine> serves <version>, for <seconds>.
until_web() { for _ in $(seq "$3"); do web "$1" 2>/dev/null | grep -x "version $2" && return 0; sleep 1; done; return 1; }
job() { on "$1" "sudo sh -c 'cat \$(ls -t /nami/state/deploy/jobs/*/state.json | head -1)'" 2>/dev/null | tr -d ' \n' | grep -o '"phase":"[a-z_]*"'; }   # the newest's

[ "$fails" -eq 0 ] || { echo "the machines aren't ready"; exit 1; }
echo "== the first deploy"
commit "Version 1"
desk "NAMI_INSTALL_URL=$B/install nami deploy $both --plan --install-nami" >"$out" 2>&1; commit "Locks"
check "nami installed by its signed installer, the plan of both" "desk nami deploy --plan"
check "deployed" "desk nami deploy $both --yes >$out && web web1 | grep 'version 1' && web db1 | grep 'version 1'"; show

echo "== a firewall that cuts ssh off: ufw"
good=$(desk git rev-parse HEAD)
as_before() { desk "rm -rf $1 && git checkout -q $good -- $1"; commit "$2"; }
on web1 "cat /etc/ufw/user.rules" 2>/dev/null >"$work/user.rules"
check "web1's own rules let ssh in" "grep -E 'dport 22 -j ACCEPT' $work/user.rules"
grep -vE 'dport 22 |### tuple ### allow tcp 22 ' "$work/user.rules" > "$work/user.rules.new"
docker exec -i "$P-desk" su ada -c 'mkdir -p ~/nami-config/web1/rules && cat > ~/nami-config/web1/rules/user.rules' < "$work/user.rules.new"
desk "printf 'system web1 {\n\tpackages {\n\t\t../shared/system.nami\n\t}\n\tfiles {\n\t\t/etc/ufw/user.rules {\n\t\t\tsource \"./rules/user.rules\"\n\t\t\tmode \"0640\"\n\t\t\treload {\n\t\t\t\t\"ufw reload\"\n\t\t\t}\n\t\t}\n\t}\n}\n' > web1/system.nami"; commit "ufw without ssh"
check_fails "the change fails" "desk 'NAMI_DEPLOY_CONTACT_SECONDS=25 nami deploy web1 --yes 2>&1'"; show
check "web1 went back, for lost contact" "said 'web1 went back' && said \"wasn't reached over a new connection\""
check "ssh gets in again, the rules are the old ones and ufw is on" "wait_ssh web1 20 && on web1 'ufw status' | grep '22/tcp' && on web1 'grep -c \"dport 22 -j ACCEPT\" /etc/ufw/user.rules' && web web1 | grep 'version 1'"
on web1 'ufw allow 8081/tcp >/dev/null && cat /etc/ufw/user.rules && ufw delete allow 8081/tcp >/dev/null' 2>/dev/null > "$work/user.rules.more"
docker exec -i "$P-desk" su ada -c 'cat > ~/nami-config/web1/rules/user.rules' < "$work/user.rules.more"; commit "ufw, one more port"
check "a ufw change that keeps ssh is deployed, and shows no drift" "desk nami deploy web1 --yes && on web1 'ufw status' | grep 8081/tcp && on web1 'iptables -S ufw-user-input' | grep 'dport 8081' && desk nami deploy status web1 | grep '✓ web1'"
as_before web1 "ufw as it was"
check "taken out of the repo, the rules from before are back in the kernel" "desk nami deploy web1 --yes && on web1 'iptables -S ufw-user-input' > $work/rules; cat $work/rules; grep 'dport 22' $work/rules && ! grep 'dport 8081' $work/rules && desk nami deploy status web1 | grep '✓ web1'"

echo "== a firewall that cuts ssh off: nftables, connections in use too"
desk "printf 'system db1 {\n\tpackages {\n\t\t../shared/system.nami\n\t}\n\tfiles {\n\t\t/etc/nftables.conf {\n\t\t\tcontent \`\n\t\t\t\t#!/usr/sbin/nft -f\n\t\t\t\tflush ruleset\n\t\t\t\ttable inet filter {\n\t\t\t\t\tchain input {\n\t\t\t\t\t\ttype filter hook input priority 0; policy drop;\n\t\t\t\t\t\tiif lo accept\n\t\t\t\t\t}\n\t\t\t\t}\n\t\t\t\t\`\n\t\t\trestarts {\n\t\t\t\t\"nftables.service\"\n\t\t\t}\n\t\t}\n\t}\n}\n' > db1/system.nami"; commit "nftables without ssh"
check_fails "the change fails" "desk 'NAMI_DEPLOY_CONTACT_SECONDS=25 nami deploy db1 --yes 2>&1'"; show
check "db1 went back, and the deployer heard of it" "said 'db1 went back'"
check "ssh gets in again, by the old rules" "wait_ssh db1 20 && on db1 'sudo nft list ruleset' | grep 'dport 22 accept' && web db1 | grep 'version 1'"
as_before db1 "nftables as it was"

echo "== a network configuration that cuts it off: netplan"
nic=$(on web1 "ip -o route get 10.0.2.2" 2>/dev/null | grep -o 'dev [a-z0-9]*' | cut -d' ' -f2)
docker exec -i "$P-desk" su ada -c 'mkdir -p ~/nami-config/web1/net && cat > ~/nami-config/web1/net/static.yaml' <<N
network:
  version: 2
  ethernets:
    $nic:
      match: {name: $nic}
      dhcp4: false
      dhcp6: false
      addresses: [192.168.77.5/24]
      routes: [{to: default, via: 192.168.77.1}]
N
desk "printf 'system web1 {\n\tpackages {\n\t\t../shared/system.nami\n\t}\n\tfiles {\n\t\t/etc/netplan/99-static.yaml {\n\t\t\tsource \"./net/static.yaml\"\n\t\t\tmode \"0600\"\n\t\t\treload {\n\t\t\t\t\"netplan apply\"\n\t\t\t}\n\t\t}\n\t}\n}\n' > web1/system.nami"; commit "A wrong static address"
check_fails "the change fails ($nic)" "desk 'NAMI_DEPLOY_CONTACT_SECONDS=25 nami deploy web1 --yes 2>&1'"; show
check "web1 went back" "said 'web1 went back'"
check "it has its address again" "wait_ssh web1 30 && on web1 'ip -4 addr show $nic' | tee $work/addr | grep 10.0.2 && ! grep 192.168.77 $work/addr && ! on web1 'test -e /etc/netplan/99-static.yaml' && web web1 | grep 'version 1'"
as_before web1 "The network as it was"

echo "== the power goes: before the change is confirmed"
version 2
docker exec -d "$P-desk" su ada -c "cd ~/nami-config && echo \$\$ > /tmp/deploy.pid && PATH=/tmp/dying:\$PATH NAMI_DEPLOY_CONTACT_SECONDS=600 exec nami deploy web1 --yes >/tmp/deploy.out 2>&1"
check "the change is made, and waits" "until_web web1 2 60 && { for _ in \$(seq 30); do job web1 | grep waiting && break; sleep 1; done; job web1 | grep waiting; }"
power_cut web1; sleep 5
check "web1 starts again" "wait_ssh web1 90 && on web1 'cut -d. -f1 /proc/uptime' | tee $work/uptime && [ \$(cat $work/uptime) -lt 200 ]"
check "and goes back by itself as it starts" "until_web web1 1 60 && job web1 | grep went_back"
check "status knows" "desk nami deploy status web1 >$out; said 'behind' && ! said 'was changed' 2>/dev/null"
check "deployed again" "desk nami deploy web1 --yes && web web1 | grep 'version 2'"

echo "== the power goes: as the change is being made, at five moments"
n=2
for wait in 0.3 0.8 1.4 2.0 3.0; do
  n=$((n + 1)); version $n
  docker exec -d "$P-desk" su ada -c "cd ~/nami-config && NAMI_DEPLOY_CONTACT_SECONDS=20 exec nami deploy web1 --yes >/tmp/deploy.out 2>&1"
  for _ in $(seq 200); do docker exec "$P-desk" grep -q '→ web1' /tmp/deploy.out 2>/dev/null && break; sleep 0.05; done
  sleep $wait; power_cut web1; sleep 5
  check "$wait s in: it starts, and serves one version whole" "wait_ssh web1 90 && sleep 5 && { until_web web1 $((n - 1)) 40 || until_web web1 $n 1; } | tee $work/v"
  sed 's/^/       /' "$work/v"; job web1 | sed 's/^/       /'
  check "$wait s in: nothing is half there, and it can be deployed to" "for _ in \$(seq 30); do docker exec $P-desk pgrep -u ada -x nami >/dev/null || break; sleep 2; done; on web1 'nami status --json' | grep '\"catalog\"' && desk nami deploy web1 --yes && web web1 | grep 'version $n' && desk nami deploy status web1 | grep '✓ web1'"
done

echo "== the power goes: after it's confirmed, the rollout still going"
n=$((n + 1)); version $n
docker exec -d "$P-desk" su ada -c "cd ~/nami-config && exec nami deploy $both --yes >/tmp/deploy.out 2>&1"
for _ in $(seq 400); do docker exec "$P-desk" grep -q '✓ web1' /tmp/deploy.out 2>/dev/null && break; sleep 0.05; done
power_cut web1
check "the rollout goes on to db1" "for _ in \$(seq 60); do docker exec $P-desk pgrep -u ada -x nami >/dev/null || break; sleep 1; done; docker exec $P-desk cat /tmp/deploy.out | tee $out | grep '✓ 2 servers'"
check "web1 starts with what was confirmed" "sleep 5; wait_ssh web1 90 && until_web web1 $n 60 && job web1 | grep deployed"
check "both are at the commit" "desk nami deploy status >$out; [ \$(grep -c '^✓' $out) = 2 ]"; show

echo "== a server that restarts in the ordinary way"
on web1 "systemctl reboot" >/dev/null 2>&1; sleep 6
check "its services come back, and nothing differs" "wait_ssh web1 90 && until_web web1 $n 60 && desk nami deploy status web1 | grep '✓ web1'"

echo "== a full disk"
# Leaves <bytes> of db1's disk, root's reserve filled too.
fill() { on db1 "sudo sh -c 'free() { echo \$((\$(stat -f -c %f /) * \$(stat -f -c %S /))); }; f=\$(free); fallocate -l \$((f - f / 50 - 4000000)) /filler; cat /dev/zero > /filler2 2>/dev/null; truncate -s -$1 /filler2; sync; echo \$((\$(free) / 1024)) KB free'" 2>/dev/null | sed 's/^/       /'; }
desk "sed -i 's/^from nixpkgs import busybox/&\nfrom nixpkgs import python3/; s/^\t\tbusybox/&\n\t\tpython3/' shared/system.nami"; n=$((n + 1)); version $n
desk "nami deploy $both --plan" >/dev/null 2>&1; commit "Its locks"
on db1 "sudo nami gc" >/dev/null 2>&1   # (the plan had it downloaded)
fill 20000000
start=$(date +%s)
check_fails "db1 has no room for a package: it's left out" "desk 'nami deploy $both --keep-going --yes 2>&1'"; show; echo "       in $(($(date +%s) - start)) s"
check "why is said" "said 'No space left on device' || said 'the disk is full'"
check "web1 has the change" "web web1 | grep 'version $n'"
check "db1 is as it was, and serves" "web db1 | grep 'version $((n - 1))' && desk nami deploy status db1 | grep 'behind'"
on db1 "sudo rm -f /filler /filler2" >/dev/null 2>&1
check "with room again it's deployed" "desk nami deploy db1 --yes && web db1 | grep 'version $n'"
for room in 0 150000 1000000 17000000 18000000 20000000; do
  n=$((n + 1)); version $n
  desk nami deploy db1 --plan >/dev/null 2>&1   # sent and built: what's left to write is the change itself
  fill $room
  desk 'nami deploy db1 --yes 2>&1' >"$out" && now=$n || now=$((n - 1)); show
  check "$room bytes left: db1 serves the version the deployer says it has" "web db1 | grep 'version $now'"
  check "$room bytes left: and says so itself" "desk nami deploy status db1 | grep -E '$([ $now = $n ] && echo '✓ db1' || echo 'behind')'"
  on db1 "sudo rm -f /filler /filler2" >/dev/null 2>&1
  check "$room bytes left: with room again it's deployed" "desk nami deploy db1 --yes && web db1 | grep 'version $n' && desk nami deploy status db1 | grep '✓ db1'"
done

n=$((n + 1)); version $n
docker exec -d "$P-desk" su ada -c "cd ~/nami-config && echo \$\$ > /tmp/deploy.pid && PATH=/tmp/dying:\$PATH NAMI_DEPLOY_CONTACT_SECONDS=45 exec nami deploy db1 --yes >/tmp/deploy.out 2>&1"
check "a change is made, and then the disk fills to the last byte" "until_web db1 $n 90 && fill 0"; tail -n 1 "$out.log"
check "not confirmed, it goes back in the room it kept" "until_web db1 $((n - 1)) 90 && job db1 | grep went_back"
on db1 "sudo rm -f /filler /filler2" >/dev/null 2>&1
check "deployed again" "desk nami deploy db1 --yes && web db1 | grep 'version $n' && desk nami deploy status db1 | grep '✓ db1'"

echo "== a slow link: 200 ms, 2 % of the packets lost"
nic=$(on db1 "ip -o route get 10.0.2.2" 2>/dev/null | grep -o 'dev [a-z0-9]*' | cut -d' ' -f2)
check "netem is on for db1" "on db1 'sudo modprobe sch_netem; sudo tc qdisc replace dev $nic root netem delay 200ms loss 2%' && on db1 'sudo tc qdisc show dev $nic' | grep netem"; tail -n 1 "$out.log" | sed 's/^/       /'
n=$((n + 1)); version $n
start=$(date +%s)
check "it's deployed all the same" "desk nami deploy $both --yes >$out && web db1 | grep 'version $n'"; show; echo "       in $(($(date +%s) - start)) s"
start=$(date +%s); check "its status" "desk nami deploy status db1 | grep '✓ db1'"; echo "       in $(($(date +%s) - start)) s"
on db1 "sudo tc qdisc del dev $nic root" >/dev/null 2>&1

echo "== a server that's off"
off db1
n=$((n + 1)); version $n
start=$(date +%s); check_fails "a deploy to both changes neither" "desk 'nami deploy $both --yes 2>&1'"; took=$(($(date +%s) - start)); show
check "said in time ($took s), and web1 is as it was" "said 'db1' && [ $took -lt 60 ] && web web1 | grep 'version $((n - 1))'"
check_fails "--keep-going does the one that's on" "desk 'nami deploy $both --yes --keep-going 2>&1'"
check "web1 has it" "web web1 | grep 'version $n'"
check "status says which is unreachable" "desk nami deploy status --json >$out; python3 -c \"import json; s={x['server']:x for x in json.load(open('$out'))['servers']}; assert s['web1']['reachable'] and not s['db1']['reachable'], s\""
up db1 "$db1_port"
check "on again, it's deployed" "wait_ssh db1 90 && desk nami deploy db1 --yes && web db1 | grep 'version $n'"
echo
[ "$fails" -eq 0 ] && echo PASS || { echo "$fails FAILED"; exit 1; }
