DEPLOY TR-069 ACS KE VPS
========================

1. Upload paket ke VPS:
     scp acs-deploy.tar.gz root@IP-VPS:/root/

2. Di VPS:
     tar xzf acs-deploy.tar.gz
     cd acs-deploy
     sudo ./install.sh

   Opsional, dashboard hanya boleh dibuka dari IP Anda (jika ufw aktif):
     sudo ADMIN_ALLOW_IP=<IP-ANDA> ./install.sh

   Jika VPS sudah menjalankan GenieACS (port 7547, 7557, 7567, 3000), pakai port CWMP lain:
     sudo CWMP_PORT=7548 ./install.sh
   Installer mengecek port lebih dulu dan berhenti dengan pesan jelas bila bentrok.

3. Catat password yang ditampilkan di akhir (juga ada di /etc/acs/acs.env).

Upgrade : upload paket baru, jalankan lagi ./install.sh (data & konfigurasi tetap).
Hapus   : sudo ./install.sh --uninstall (data di /var/lib/acs tidak dihapus).
Log     : journalctl -u acs -f
Restart : systemctl restart acs
Backup  : sqlite3 /var/lib/acs/acs.db ".backup '/root/acs-backup.db'"  + folder /var/lib/acs/files

Binary bawaan butuh glibc >= 2.34 (Ubuntu 22.04+, Debian 12+, Alma/Rocky 9+).
Di sistem lebih lama installer otomatis build dari source (butuh ~1 GB disk & beberapa menit).
Port: 7547/tcp harus terbuka untuk ONT; 8080/tcp sebaiknya dibatasi untuk IP admin.
