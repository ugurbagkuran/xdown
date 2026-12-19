# xdown Rust VPS Kurulum Rehberi (Azure 1 GB RAM / 1 vCPU)

## 1. Sunucu Hazırlığı (Ubuntu)
1 GB RAM'de özellikle FFmpeg veya büyük dosya işlemleri için **2 GB swap** ve **ffmpeg** kurun:

```bash
sudo fallocate -l 2G /swapfile
sudo chmod 600 /swapfile
sudo mkswap /swapfile
sudo swapon /swapfile
echo '/swapfile none swap sw 0 0' | sudo tee -a /etc/fstab

sudo apt-get update && sudo apt-get install -y ffmpeg ca-certificates
```

## 2. Bare-Metal Systemd (Önerilen — en düşük RAM tüketimi ~15–25 MB)
Docker overhead'i olmadan tek binary olarak çalıştırmak 1 GB RAM sunucuda en verimli yöntemdir:

```bash
sudo mkdir -p /opt/xdown/downloads
# Repo dosyalarını (index.html, app.js, style.css, download.svg, manifest.json, js/) ve
# derlenmiş rust-server/target/release/xdown-server binary'sini /opt/xdown içine kopyalayın.
sudo cp /opt/xdown/deploy/xdown.service /etc/systemd/system/xdown.service
# XDOWN_USER ve XDOWN_PASS değerlerini düzenleyin!
sudo nano /etc/systemd/system/xdown.service

sudo systemctl daemon-reload
sudo systemctl enable --now xdown
sudo systemctl status xdown
```

> Sunucunun kendisinde `cargo build --release` derlemek 1 GB RAM'de swap gerektirir; en hızlısı GitHub Actions veya yerel makinede derleyip binary'yi sunucuya `scp` ile atmaktır.

## 3. Docker ile Kurulum (Alternatif)
```bash
cd deploy
# docker-compose.yml içindeki XDOWN_USER ve XDOWN_PASS alanlarını güncelleyin
docker compose up -d --build
```

## 4. HTTPS (Caddy ile Otomatik SSL)
Telefonunuza PWA olarak kurmak ve şifrenin güvenli gitmesi için domain yönlendirip Caddy kurun:

```caddyfile
xdown.senindomainin.com {
    reverse_proxy 127.0.0.1:3000
}
```

## 5. Azure Çıkış Trafiği (Egress) & Bulut Transfer İpucu
- Azure'da aylık ilk **100 GB çıkış (egress) trafiği ücretsizdir**.
- Doğrudan telefondan indirme (`Cihaza İndir`) HTTP Range (`206`) destekler, koparsa devam eder.
- Aylık 100 GB'ı korumak veya daha hızlı link paylaşmak için web arayüzündeki **Transfer Linki** butonunu (veya Ayarlar → **otomatik transfer linki**) kullanın: sunucu dosyayı RAM'e almadan stream ederek **Gofile.io**'ya (hata olursa otomatik **Buzzheavier**'a) yükler ve hazır linki saklar.
- Eşzamanlı görev (`maxConcurrentTasks`) varsayılan **4** (maks **10**), global HTTP bağlantı limiti **32** ve FFmpeg aynı anda **1** işlem çalışacak şekilde 1 vCPU / 1 GB RAM için ayarlanmıştır.
