#!/usr/bin/env bash
# =============================================================================
#  Installer TR-069 ACS untuk VPS Linux (systemd).  Jalankan sebagai root:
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
#  CWMP_PORT/ADMIN_PORT hanya dipakai saat install pertama; setelah itu ubah di /etc/acs/acs.env.
#
#  Menjalankan ulang script = upgrade: binary & unit diperbarui, /etc/acs/acs.env dan data dipertahankan.
#  Uninstall (data tetap disimpan):  sudo ./install.sh --uninstall
# =============================================================================
set -euo pipefail

APP=acs
APP_USER=acs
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
  c_ok "ACS dihapus. Data ($DATA_DIR) dan konfigurasi ($ENV_FILE) TIDAK dihapus."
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
if [[ -f "$ENV_FILE" ]]; then
  CWMP_PORT=$(get CWMP_PORT); ADMIN_PORT=$(get ADMIN_PORT)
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
check_port() {
  local owner; owner=$(port_owner "$1")
  [[ -z "$owner" || "$owner" == "acs-tr069" ]] && return 0
  local hint="sudo $2=<port-lain> ./install.sh"
  [[ -f "$ENV_FILE" ]] && hint="ubah $2 di $ENV_FILE lalu jalankan ulang ./install.sh"
  die "Port $1 ($2) sudah dipakai oleh proses: $owner
   (GenieACS memakai 7547 CWMP, 7557, 7567, 3000). Pilih port lain: $hint"
}
check_port "$CWMP_PORT" CWMP_PORT
check_port "$ADMIN_PORT" ADMIN_PORT
c_ok "Port bebas: CWMP $CWMP_PORT, dashboard $ADMIN_PORT"

# ----------------------------------------------------------------- 1. user & folder
c_info "Menyiapkan user dan folder"
id "$APP_USER" &>/dev/null || useradd --system --home-dir "$DATA_DIR" --shell /usr/sbin/nologin "$APP_USER"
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
  sed -e "s|^CWMP_PORT=.*|CWMP_PORT=$CWMP_PORT|" \
      -e "s|^ADMIN_PORT=.*|ADMIN_PORT=$ADMIN_PORT|" \
      -e "s|__ADMIN_PASS__|$ADMIN_PASS_GEN|" \
      -e "s|__CWMP_PASSWORD__|$CWMP_PASS_GEN|" \
      -e "s|__ACS_PUBLIC_URL__|$ACS_PUBLIC_URL|" \
      "$HERE/acs.env.example" > "$ENV_FILE"
  c_ok "Konfigurasi dibuat: $ENV_FILE (password acak)"
else
  c_ok "Konfigurasi lama dipertahankan: $ENV_FILE"
fi
chown root:"$APP_USER" "$ENV_FILE"
chmod 640 "$ENV_FILE"

CWMP_PORT=$(get CWMP_PORT); ADMIN_PORT=$(get ADMIN_PORT); BIND_ADDR=$(get BIND_ADDR)

# ----------------------------------------------------------------- 4. systemd
install -m 0644 "$HERE/acs.service" "$UNIT"
systemctl daemon-reload
systemctl enable --quiet acs.service
systemctl start acs.service || { journalctl -u acs.service -n 30 --no-pager; die "Service gagal start — lihat log di atas"; }
c_ok "Service systemd aktif & otomatis jalan saat boot"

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
[[ $ok == 1 ]] || { journalctl -u acs.service -n 30 --no-pager; die "ACS tidak merespons — lihat log di atas"; }
c_ok "ACS berjalan ($(systemctl show -p MainPID --value acs.service))"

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
[[ $FIRST_INSTALL == 1 ]] && c_warn "Simpan password di atas sekarang — hanya ditampilkan sekali (atau lihat $ENV_FILE)."
exit 0
