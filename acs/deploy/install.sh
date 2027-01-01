#!/usr/bin/env bash
# =============================================================================
#  Installer RACS (TR-069 ACS) untuk VPS Linux (systemd).  Jalankan sebagai root:
#
#     tar xzf acs-deploy.tar.gz && cd acs-deploy && sudo ./install.sh
#  atau langsung dari git clone (otomatis build dari source):
#     git clone <repo> && cd <repo>/acs/deploy && sudo ./install.sh
#
#  Opsi (environment variable, semuanya opsional):
#     ACS_PUBLIC_URL=http://1.2.3.4:7547   URL port CWMP yang dijangkau CPE (default: auto-deteksi IP publik)
#     ADMIN_ALLOW_IP=203.0.113.5          Jika ufw aktif: buka port dashboard 8080 hanya untuk IP ini
#     CWMP_PORT=7548                      Port CWMP (default 7547). Ganti jika 7547 dipakai ACS lain, mis. GenieACS
#     ADMIN_PORT=8080                     Port dashboard (default 8080)
#     FORCE_BUILD=1                       Selalu build dari source (abaikan binary bawaan)
#     ON_CONFLICT=ask|port|stop|stop-genieacs|abort
#                                         Jika port sudah dipakai layanan lain (mis. GenieACS):
#                                           ask   = tanya interaktif (default bila ada terminal)
#                                           port  = RACS otomatis pakai port bebas berikutnya
#                                           stop  = nonaktifkan layanan/container pemilik port saja
#                                           stop-genieacs = nonaktifkan SEMUA layanan GenieACS
#                                           abort = berhenti dengan pesan (default tanpa terminal)
#     STOP_GENIEACS=1                     Nonaktifkan semua layanan GenieACS (cwmp, nbi, fs, ui)
#                                         sebelum cek port, mis.:  sudo STOP_GENIEACS=1 ADMIN_PORT=3000 ./install.sh
#  CWMP_PORT/ADMIN_PORT yang diberikan saat upgrade juga ditulis ke /etc/acs/acs.env.
#
#  Menjalankan ulang script = upgrade: binary & unit diperbarui, /etc/acs/acs.env dan data dipertahankan.
#  Uninstall (data tetap disimpan):  sudo ./install.sh --uninstall
# =============================================================================
set -euo pipefail

APP=acs
APP_USER=""   # ditentukan di langkah 1: 'acs' bila itu akun sistem, selain itu 'acs-tr069'
BIN_DIR=/opt/acs
DATA_DIR=/var/lib/acs
ENV_DIR=/etc/acs
ENV_FILE=$ENV_DIR/acs.env
UNIT=/etc/systemd/system/acs.service
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Source untuk build: folder source/ di tarball, atau folder induk saat dijalankan dari git clone.
if [[ -f "$HERE/source/Cargo.toml" ]]; then SRC_DIR="$HERE/source"
elif [[ -f "$HERE/../Cargo.toml" ]]; then SRC_DIR="$(cd "$HERE/.." && pwd)"
else SRC_DIR=""; fi

c_ok()   { printf '\033[32m✔\033[0m %s\n' "$*"; }
c_info() { printf '\033[36m➜\033[0m %s\n' "$*"; }
c_warn() { printf '\033[33m!\033[0m %s\n' "$*"; }
die()    { printf '\033[31m✘ %s\033[0m\n' "$*" >&2; exit 1; }

[[ $EUID -eq 0 ]] || die "Jalankan sebagai root: sudo ./install.sh"
command -v systemctl >/dev/null || die "systemd tidak ditemukan"

# ----------------------------------------------------------------- uninstall
if [[ "${1:-}" == "--uninstall" ]]; then
  systemctl disable --now acs.service 2>/dev/null || true
  rm -f "$UNIT" && systemctl daemon-reload
  rm -rf "$BIN_DIR"
  c_ok "RACS dihapus. Data ($DATA_DIR) dan konfigurasi ($ENV_FILE) TIDAK dihapus."
  LIST=$ENV_DIR/disabled-by-installer
  if [[ -s "$LIST" ]]; then
    c_info "Layanan yang dulu dinonaktifkan installer:"; sed 's/^/     /' "$LIST"
    a=n; [[ -r /dev/tty ]] && { read -r -p "   Aktifkan kembali sekarang? [Y/n]: " a </dev/tty || a=n; a=${a:-y}; }
    if [[ "$a" =~ ^[yY] ]]; then
      while IFS=: read -r kind name policy; do
        case "$kind" in
          systemd) systemctl enable --now "$name" && c_ok "Diaktifkan: $name" || c_warn "Gagal mengaktifkan $name" ;;
          docker)  { docker update --restart="${policy:-no}" "$name" >/dev/null && docker start "$name" >/dev/null; } \
                     && c_ok "Container dijalankan: $name" || c_warn "Gagal menjalankan container $name" ;;
        esac
      done < "$LIST"
      rm -f "$LIST"
    else
      c_warn "Aktifkan manual: systemctl enable --now <unit>  /  docker start <container>"
    fi
  fi
  exit 0
fi

[[ "$(uname -m)" == "x86_64" ]] || FORCE_BUILD=1

# Catatan: hindari `cmd | head` di bawah `set -o pipefail` (SIGPIPE membuat pipeline dianggap gagal).
rand() { local s; s=$(head -c 64 /dev/urandom | base64 -w0 | tr -dc 'A-Za-z0-9'); echo "${s:0:${1:-20}}"; }

glibc_ok() {
  local v; v=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}') || true
  [[ -n "$v" ]] || v=0.0
  [[ "$(printf '%s\n2.34\n' "$v" | sort -V | sed -n 1p)" == "2.34" ]]
}

get() { { grep -E "^$1=" "$ENV_FILE" 2>/dev/null || true; } | tail -1 | cut -d= -f2-; }

# ----------------------------------------------------------------- 0. cek port (sebelum memasang apa pun)
# Port yang diminta lewat environment menang atas nilai di acs.env lama.
if [[ -f "$ENV_FILE" ]]; then
  CWMP_PORT=${CWMP_PORT:-$(get CWMP_PORT)}; ADMIN_PORT=${ADMIN_PORT:-$(get ADMIN_PORT)}
fi
CWMP_PORT=${CWMP_PORT:-7547}; ADMIN_PORT=${ADMIN_PORT:-8080}
[[ "$CWMP_PORT" =~ ^[0-9]+$ && "$ADMIN_PORT" =~ ^[0-9]+$ && "$CWMP_PORT" != "$ADMIN_PORT" ]] \
  || die "CWMP_PORT ($CWMP_PORT) dan ADMIN_PORT ($ADMIN_PORT) harus angka dan berbeda"

# Nama proses yang sedang LISTEN di port $1 (kosong jika bebas).
port_owner() {
  command -v ss >/dev/null || return 0
  ss -Hltnp "sport = :$1" 2>/dev/null | { grep -oE 'users:\(\("[^"]+"' || true; } \
    | sed -E 's/^users:\(\("//; s/"$//' | sort -u | tr '\n' ' ' | sed 's/ $//'
}
port_pid() { ss -Hltnp "sport = :$1" 2>/dev/null | { grep -oE 'pid=[0-9]+' || true; } | sed -n '1s/pid=//p'; }
# Unit systemd pemilik PID $1 (kosong jika tidak diketahui).
pid_unit() {
  local u; u=$(ps -o unit= -p "$1" 2>/dev/null | tr -d ' ') || true
  [[ -n "$u" && "$u" != "-" ]] || u=$({ grep -oE '[^/]+\.service' "/proc/$1/cgroup" 2>/dev/null || true; } | tail -1)
  echo "$u"
}
# Unit yang tidak boleh dimatikan installer (mematikannya bisa merusak sistem).
unit_protected() {
  case "$1" in
    ""|acs.service|docker.service|containerd.service|podman*|ssh.service|sshd.service|dbus*|systemd-*|user@*|init.scope|*.scope) return 0 ;;
  esac
  return 1
}
docker_container_on() {
  command -v docker >/dev/null || return 0
  { docker ps --filter "publish=$1" --format '{{.Names}}' 2>/dev/null || true; } | sed -n 1p
}
next_free_port() {
  local p=$1 other=$2
  while [[ -n "$(port_owner "$p")" || "$p" == "$other" ]]; do p=$((p + 1)); done
  echo "$p"
}
ask() { local a; read -r -p "$1" a </dev/tty || a=""; echo "${a:-$2}"; }
can_ask() { [[ -r /dev/tty ]] && { : </dev/tty; } 2>/dev/null; }

DISABLED_LIST=$ENV_DIR/disabled-by-installer
PORT_CHANGED=0

# Ganti port $1 (nama var) dari $2 ke $3: variabel + acs.env (jika sudah ada).
switch_port() {
  local var=$1 old=$2 new=$3
  printf -v "$var" '%s' "$new"
  if [[ -f "$ENV_FILE" ]]; then
    sed -i "s|^$var=.*|$var=$new|" "$ENV_FILE"
    [[ "$var" == CWMP_PORT ]] && sed -i -E "s#^(ACS_PUBLIC_URL=.*):$old(/.*)?\$#\1:$new\2#" "$ENV_FILE"
  fi
  [[ "$var" == CWMP_PORT ]] && PORT_CHANGED=1
  c_ok "$var dipindah ke $new"
}

record() { mkdir -p "$ENV_DIR"; grep -qxF "$1" "$DISABLED_LIST" 2>/dev/null || echo "$1" >> "$DISABLED_LIST"; }
stop_unit() {
  systemctl disable --now "$1"
  record "systemd:$1"
  c_ok "Service $1 dihentikan & dinonaktifkan dari boot"
}
stop_container() {
  local policy; policy=$(docker inspect -f '{{.HostConfig.RestartPolicy.Name}}' "$1" 2>/dev/null) || true
  docker update --restart=no "$1" >/dev/null
  docker stop "$1" >/dev/null
  record "docker:$1:${policy:-no}"
  c_ok "Container Docker '$1' dihentikan & tidak auto-start lagi"
}
wait_port_free() {
  for _ in $(seq 1 10); do [[ -z "$(port_owner "$1")" ]] && return 0; sleep 1; done
  die "Port $1 masih dipakai oleh: $(port_owner "$1") — hentikan manual lalu jalankan ulang"
}
# Matikan pemilik port: unit systemd (disable --now) atau container Docker (stop + restart=no).
stop_owner() {
  local port=$1 unit=$2 container=$3
  if [[ -n "$container" ]]; then stop_container "$container"; else stop_unit "$unit"; fi
  wait_port_free "$port"
}

# Layanan GenieACS yang aktif/enabled: unit systemd genieacs* dan container berimage genieacs.
genieacs_units() {
  local u
  # `systemctl list-unit-files` keluar dengan kode 1 bila tidak ada yang cocok → `|| true` (pipefail).
  { systemctl list-units --type=service --all --no-legend --plain 'genieacs*' 2>/dev/null || true
    systemctl list-unit-files --type=service --no-legend 'genieacs*' 2>/dev/null || true
  } | awk '{print $1}' | sort -u | while read -r u; do
    [[ "$u" == *.service ]] || continue
    if systemctl is-active --quiet "$u" || systemctl is-enabled --quiet "$u" 2>/dev/null; then echo "$u"; fi
  done
}
genieacs_containers() {
  command -v docker >/dev/null || return 0
  { docker ps --format '{{.Names}}	{{.Image}}' 2>/dev/null || true; } | awk -F'\t' 'tolower($2) ~ /genieacs/ {print $1}'
}
genieacs_summary() { { genieacs_units; genieacs_containers; } | tr '\n' ' ' | sed 's/ $//'; }
# Hentikan semua layanan GenieACS. $1=1 berarti tanpa konfirmasi.
stop_genieacs() {
  local units containers u
  units=$(genieacs_units); containers=$(genieacs_containers)
  if [[ -z "$units$containers" ]]; then c_info "Tidak ada layanan GenieACS yang aktif"; return 0; fi
  c_info "Layanan GenieACS ditemukan: $(echo $units $containers)"
  if [[ "${1:-0}" != 1 ]] && can_ask; then
    [[ "$(ask "   Hentikan & nonaktifkan semuanya? [y/N]: " n)" =~ ^[yY] ]] || die "Dibatalkan"
  fi
  for u in $units; do stop_unit "$u"; done
  for u in $containers; do stop_container "$u"; done
  c_info "MongoDB tidak disentuh (data GenieACS tetap utuh)"
}

# Selesaikan bentrok port. ON_CONFLICT = ask (default jika ada terminal) | port | stop | abort (default tanpa terminal).
resolve_port() {
  local var=$1 port=${!1} other=$2 owner pid unit="" container="" stoppable=0 what mode genie=0
  owner=$(port_owner "$port")
  [[ -z "$owner" || "$owner" == "acs-tr069" ]] && return 0

  pid=$(port_pid "$port")
  if [[ "$owner" == docker-proxy* ]]; then
    container=$(docker_container_on "$port")
    [[ -n "$container" ]] && stoppable=1 && what="container Docker '$container'"
  elif [[ -n "$pid" ]]; then
    unit=$(pid_unit "$pid")
    unit_protected "$unit" || { stoppable=1; what="service systemd $unit"; }
  fi
  local suggest; suggest=$(next_free_port $((port + 1)) "$other")
  if [[ "$unit" == genieacs* ]] || { [[ -n "$container" ]] && genieacs_containers | grep -qxF "$container"; }; then genie=1; fi

  c_warn "Port $port ($var) sudah dipakai oleh proses '$owner'${unit:+ (unit: $unit)}${container:+ (container: $container)}"
  mode=${ON_CONFLICT:-}
  if [[ -z "$mode" ]]; then
    if can_ask; then
      echo "   1) Pakai port lain untuk RACS (saran: $suggest) — layanan lain tetap jalan"
      if [[ $stoppable == 1 ]]; then
        echo "   2) Nonaktifkan $what — CPE yang mengarah ke port $port akan pindah ke RACS"
      else
        echo "   2) (tidak tersedia: pemilik port tidak bisa dimatikan otomatis dengan aman)"
      fi
      if [[ $genie == 1 ]]; then
        echo "   3) Hentikan SEMUA layanan GenieACS ($(genieacs_summary))"
      else
        echo "   3) (tidak tersedia: pemilik port bukan GenieACS)"
      fi
      echo "   4) Batal"
      case "$(ask "   Pilih [1/2/3/4] (default 1): " 1)" in
        1) mode=port ;;
        2) mode=stop ;;
        3) mode=stop-genieacs ;;
        *) mode=abort ;;
      esac
    else
      mode=abort
    fi
  fi

  case "$mode" in
    port)
      if can_ask && [[ -z "${ON_CONFLICT:-}" ]]; then
        suggest=$(ask "   Port baru untuk $var [$suggest]: " "$suggest")
        [[ "$suggest" =~ ^[0-9]+$ && "$suggest" != "$other" && -z "$(port_owner "$suggest")" ]] \
          || die "Port $suggest tidak valid / sedang dipakai"
      fi
      switch_port "$var" "$port" "$suggest" ;;
    stop)
      [[ $stoppable == 1 ]] || die "Pemilik port $port ('$owner'${unit:+, $unit}) tidak bisa dimatikan otomatis dengan aman. Hentikan manual atau pakai ON_CONFLICT=port"
      if [[ -z "${ON_CONFLICT:-}" ]]; then
        [[ "$(ask "   Yakin menonaktifkan $what? [y/N]: " n)" =~ ^[yY] ]] || die "Dibatalkan"
      fi
      stop_owner "$port" "$unit" "$container" ;;
    stop-genieacs)
      [[ $genie == 1 ]] || die "Pemilik port $port ('$owner') bukan GenieACS. Pakai ON_CONFLICT=stop atau ON_CONFLICT=port"
      stop_genieacs "$([[ -n "${ON_CONFLICT:-}" ]] && echo 1 || echo 0)"
      wait_port_free "$port" ;;
    abort|*)
      die "Port $port ($var) bentrok dengan '$owner'. Jalankan ulang dengan salah satu:
   sudo ON_CONFLICT=port ./install.sh   # RACS pakai port lain (mis. $suggest)
   sudo ON_CONFLICT=stop ./install.sh   # nonaktifkan ${what:-pemilik port} (jika aman)$([[ $genie == 1 ]] && printf '\n   sudo STOP_GENIEACS=1 ./install.sh    # nonaktifkan semua layanan GenieACS')
   sudo $var=<port> ./install.sh   # tentukan port sendiri" ;;
  esac
}
[[ "${STOP_GENIEACS:-0}" == 1 ]] && stop_genieacs 1
resolve_port CWMP_PORT "$ADMIN_PORT"
resolve_port ADMIN_PORT "$CWMP_PORT"
# Upgrade: tulis port yang diminta (atau hasil pemindahan) ke acs.env lama.
if [[ -f "$ENV_FILE" ]]; then
  for v in CWMP_PORT ADMIN_PORT; do
    old=$(get "$v")
    if [[ -n "$old" && "$old" != "${!v}" ]]; then switch_port "$v" "$old" "${!v}"; fi
  done
fi
c_ok "Port bebas: CWMP $CWMP_PORT, dashboard $ADMIN_PORT"

# ----------------------------------------------------------------- 1. user & folder
c_info "Menyiapkan user dan folder"
# Akun sistem = UID < 1000 dan tanpa shell login. Akun biasa (mis. akun hosting Virtualmin
# bernama 'acs') TIDAK dipakai, supaya pemiliknya tidak bisa membaca password & database RACS.
is_system_user() {
  local uid shell
  IFS=: read -r _ _ uid _ _ _ shell < <(getent passwd "$1") || return 1
  [[ "$uid" -lt 1000 && ( "$shell" == */nologin || "$shell" == */false ) ]]
}
for u in acs acs-tr069; do
  if ! id "$u" &>/dev/null; then
    useradd --system --home-dir "$DATA_DIR" --shell /usr/sbin/nologin "$u"; APP_USER=$u; break
  elif is_system_user "$u"; then
    APP_USER=$u; break
  else
    c_warn "User '$u' sudah ada sebagai akun biasa ($(getent passwd "$u" | cut -d: -f5,6,7)) — tidak dipakai untuk RACS"
  fi
done
[[ -n "$APP_USER" ]] || die "User 'acs' dan 'acs-tr069' sudah dipakai akun biasa. Buat user sistem secara manual."
OLD_USER=$(systemctl show -p User --value acs.service 2>/dev/null || true)
if [[ -n "$OLD_USER" && "$OLD_USER" != "$APP_USER" ]]; then
  c_info "Service dipindah dari user '$OLD_USER' ke user sistem '$APP_USER'"
  systemctl stop acs.service 2>/dev/null || true
fi
mkdir -p "$BIN_DIR" "$DATA_DIR/files" "$ENV_DIR"
chown -R "$APP_USER:$APP_USER" "$DATA_DIR"
chmod 750 "$DATA_DIR"

# ----------------------------------------------------------------- 2. binary
NEW_BIN="$HERE/acs-tr069"
if [[ "${FORCE_BUILD:-0}" == "1" ]] || ! glibc_ok || ! "$NEW_BIN" --help &>/dev/null; then
  if [[ ! -x "$NEW_BIN" ]]; then
    c_warn "Binary siap pakai tidak ada di paket ini — build dari source"
  else
    c_warn "Binary bawaan tidak bisa dipakai di sistem ini (glibc < 2.34 / arsitektur lain) — build dari source"
  fi
  [[ -n "$SRC_DIR" ]] || die "Source code tidak ditemukan (butuh source/Cargo.toml atau ../Cargo.toml)"
  c_info "Build butuh ~1 GB disk & beberapa menit"
  if command -v apt-get >/dev/null; then
    apt-get update -qq && apt-get install -y -qq build-essential curl ca-certificates >/dev/null
  elif command -v dnf >/dev/null; then
    dnf install -y -q gcc make curl ca-certificates
  elif command -v yum >/dev/null; then
    yum install -y -q gcc make curl ca-certificates
  fi
  if ! command -v cargo >/dev/null && [[ ! -x "$HOME/.cargo/bin/cargo" ]]; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  fi
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
  (cd "$SRC_DIR" && cargo build --release --locked)
  NEW_BIN="$SRC_DIR/target/release/acs-tr069"
fi

if systemctl is-active --quiet acs.service; then
  c_info "Service sedang berjalan — dihentikan sementara untuk upgrade"
  systemctl stop acs.service
fi
install -m 0755 "$NEW_BIN" "$BIN_DIR/acs-tr069"
c_ok "Binary terpasang: $BIN_DIR/acs-tr069"

# ----------------------------------------------------------------- 3. konfigurasi
FIRST_INSTALL=0
if [[ ! -f "$ENV_FILE" ]]; then
  FIRST_INSTALL=1
  if [[ -z "${ACS_PUBLIC_URL:-}" ]]; then
    PUBLIC_IP=$(curl -s -4 -m 5 https://api.ipify.org || true)
    [[ -n "$PUBLIC_IP" ]] || PUBLIC_IP=$(hostname -I | awk '{print $1}')
    ACS_PUBLIC_URL="http://$PUBLIC_IP:$CWMP_PORT"
  fi
  ADMIN_PASS_GEN=$(rand 20)
  CWMP_PASS_GEN=$(rand 20)
  CR_PASS_GEN=$(rand 16)   # kredensial Connection Request, berbeda di setiap pemasangan
  sed -e "s|^CWMP_PORT=.*|CWMP_PORT=$CWMP_PORT|" \
      -e "s|^ADMIN_PORT=.*|ADMIN_PORT=$ADMIN_PORT|" \
      -e "s|__ADMIN_PASS__|$ADMIN_PASS_GEN|" \
      -e "s|__CWMP_PASSWORD__|$CWMP_PASS_GEN|" \
      -e "s|__CR_PASSWORD__|$CR_PASS_GEN|" \
      -e "s|__ACS_PUBLIC_URL__|$ACS_PUBLIC_URL|" \
      "$HERE/acs.env.example" > "$ENV_FILE"
  c_ok "Konfigurasi dibuat: $ENV_FILE (password acak)"
else
  c_ok "Konfigurasi lama dipertahankan: $ENV_FILE"
  # Tidak diganti otomatis: modem yang sudah diatur dengan nilai lama akan menolak Connection Request.
  if [[ "$(get CR_PASSWORD)" == "msn" ]]; then
    c_warn "Connection Request masih memakai password bawaan lama (msn) yang mudah ditebak."
    echo "      Ganti CR_PASSWORD di $ENV_FILE dan di modem, lalu: systemctl restart acs"
  fi
fi
chown root:"$APP_USER" "$ENV_FILE"
chmod 640 "$ENV_FILE"

CWMP_PORT=$(get CWMP_PORT); ADMIN_PORT=$(get ADMIN_PORT); BIND_ADDR=$(get BIND_ADDR)

# ----------------------------------------------------------------- 4. systemd
sed -e "s/^User=.*/User=$APP_USER/" -e "s/^Group=.*/Group=$APP_USER/" "$HERE/acs.service" > "$UNIT"
chmod 0644 "$UNIT"
systemctl daemon-reload
systemctl enable --quiet acs.service
systemctl start acs.service || { journalctl -u acs.service -n 30 --no-pager; die "Service gagal start — lihat log di atas"; }
c_ok "Service systemd aktif & otomatis jalan saat boot (user: $APP_USER)"

# ----------------------------------------------------------------- 5. firewall (ufw)
if command -v ufw >/dev/null && ufw status 2>/dev/null | grep "Status: active" >/dev/null; then
  ufw allow "${CWMP_PORT:-7547}/tcp" comment 'ACS CWMP' >/dev/null
  c_ok "ufw: port ${CWMP_PORT:-7547}/tcp (CWMP) dibuka"
  if [[ -n "${ADMIN_ALLOW_IP:-}" ]]; then
    ufw allow from "$ADMIN_ALLOW_IP" to any port "${ADMIN_PORT:-8080}" proto tcp comment 'ACS dashboard' >/dev/null
    c_ok "ufw: dashboard ${ADMIN_PORT:-8080}/tcp dibuka hanya untuk $ADMIN_ALLOW_IP"
  else
    c_warn "ufw: port dashboard ${ADMIN_PORT:-8080} TIDAK dibuka. Buka untuk IP Anda saja:"
    echo "      sudo ufw allow from <IP-ANDA> to any port ${ADMIN_PORT:-8080} proto tcp"
  fi
elif command -v firewall-cmd >/dev/null && firewall-cmd --state &>/dev/null; then
  firewall-cmd --quiet --permanent --add-port="${CWMP_PORT:-7547}/tcp"
  c_ok "firewalld: port ${CWMP_PORT:-7547}/tcp (CWMP) dibuka"
  if [[ -n "${ADMIN_ALLOW_IP:-}" ]]; then
    firewall-cmd --quiet --permanent --add-rich-rule="rule family=ipv4 source address=$ADMIN_ALLOW_IP port port=${ADMIN_PORT:-8080} protocol=tcp accept"
    c_ok "firewalld: dashboard ${ADMIN_PORT:-8080}/tcp dibuka hanya untuk $ADMIN_ALLOW_IP"
  else
    c_warn "firewalld: port dashboard ${ADMIN_PORT:-8080} TIDAK dibuka. Jalankan ulang dengan ADMIN_ALLOW_IP=<IP-ANDA>"
  fi
  firewall-cmd --quiet --reload
else
  c_warn "Tidak ada firewall aktif (ufw/firewalld): dashboard port ${ADMIN_PORT:-8080} TERBUKA untuk publik via HTTP."
  c_warn "Disarankan: batasi ke IP Anda, atau set BIND_ADDR=127.0.0.1 lalu akses lewat SSH tunnel / reverse proxy HTTPS."
fi

# ----------------------------------------------------------------- 6. health check
CHECK_HOST=127.0.0.1
[[ -n "${BIND_ADDR:-}" && "$BIND_ADDR" != "0.0.0.0" && "$BIND_ADDR" != "::" ]] && CHECK_HOST=$BIND_ADDR
ok=0
for _ in $(seq 1 15); do
  if curl -fs -m 2 "http://$CHECK_HOST:${ADMIN_PORT:-8080}/healthz" >/dev/null; then ok=1; break; fi
  sleep 1
done
[[ $ok == 1 ]] || { journalctl -u acs.service -n 30 --no-pager; die "RACS tidak merespons — lihat log di atas"; }
c_ok "RACS berjalan ($(systemctl show -p MainPID --value acs.service))"

PUB=$(get ACS_PUBLIC_URL); HOST=${PUB#http://}; HOST=${HOST%%:*}
echo
echo "=================================================================="
echo " Dashboard  : http://$HOST:${ADMIN_PORT:-8080}"
echo " Login      : $(get ADMIN_USER) / $( [[ $FIRST_INSTALL == 1 ]] && get ADMIN_PASS || echo '(tidak berubah — lihat ADMIN_PASS di acs.env, atau password yang diset dari panel)')"
echo
echo " Setting di ONT/router (menu TR-069):"
echo "   ACS URL                 : http://$HOST:${CWMP_PORT:-7547}/"
echo "   ACS username / password : $(get CWMP_USERNAME) / $(get CWMP_PASSWORD)"
echo "   Connection Request      : $(get CR_USERNAME) / $(get CR_PASSWORD)"
echo
echo " Konfigurasi : $ENV_FILE   (ubah lalu: systemctl restart acs)"
echo " Data & DB   : $DATA_DIR"
echo " Log         : journalctl -u acs -f"
echo "=================================================================="
[[ $PORT_CHANGED == 1 ]] && c_warn "Port CWMP berbeda dari default — pastikan ACS URL di ONT memakai port ${CWMP_PORT}."
[[ -s "$DISABLED_LIST" ]] && c_warn "Dinonaktifkan oleh installer: $(tr '\n' ' ' < "$DISABLED_LIST")— dipulihkan otomatis oleh --uninstall."
[[ $FIRST_INSTALL == 1 ]] && c_warn "Simpan password di atas sekarang — hanya ditampilkan sekali (atau lihat $ENV_FILE)."
exit 0
