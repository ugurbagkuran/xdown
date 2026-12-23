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
sudo chown -R ubuntu:ubuntu /opt/xdown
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

## 5. Azure 100 GB Çıkış Trafiği (Egress) & 0 MB Kota Çözümü
- Azure'da aylık ilk **100 GB çıkış (egress) trafiği ücretsizdir**; sonrası GB başına ücretlendirilir.
- **Önemli:** Azure VM'den çıkan **her** veri (doğrudan `Cihaza İndir`, tarayıcıdan izleme **ve** Gofile/Buzzheavier transfer yüklemesi dahil) bu 100 GB çıkış kotasından düşer. Bu yüzden web arayüzündeki **Kuyruk** ve **Ayarlar** sekmesinde gerçek zamanlı aylık egress sayacı eklenmiştir.

### Çözüm 1: Sıfır Kota (0 MB Azure Egress) — Cloudflare Worker Relay + Direkt İndir
En kolay ve ücretsiz çözüm, video akışının Azure VM üzerinden değil doğrudan kullanıcının cihazına / ücretsiz Cloudflare edge üzerinden gitmesidir:
- **AnimePlease** kaynakları (gömülü Türkçe altyazılı direkt MP4) hiçbir ek kurulum gerektirmeden doğrudan cihazınızdan izlenip indirilebilir (**0 MB Azure egress**).
- **Film / Dizi / HLS** kaynaklarını da 0 MB sunucu kotasıyla indirmek için:
  1. Ücretsiz bir Cloudflare hesabı açın (kredi kartı gerekmez; Workers Free planında günde 100.000 istek ve **sınırsız ücretsiz trafik** vardır).
  2. **Workers & Pages → Create Worker** yolundan yeni bir Worker oluşturun.
  3. Bu repodaki `deploy/cf-worker-relay.js` dosyasının içeriğini (veya Ayarlar → **Worker Kodunu Kopyala** butonunu) yapıştırıp **Deploy** edin.
  4. *(Önerilen)* Worker → **Settings → Variables** kısmından `RELAY_SECRET` adında rastgele bir gizli anahtar ekleyin.
  5. xdown → **Ayarlar → Sıfır Kota & Relay** bölümüne Worker adresini (`https://xdown-relay.kullanici.workers.dev`) ve anahtarı girip **Test Et** ve **Kaydet**'e basın.

### Çözüm 2: 10 TB/ay Ücretsiz Sunucu — Oracle Cloud Always Free
Sunucu diskine toplu arka plan indirme ve tarayıcıdan doğrudan izlemeyi sık kullanıyorsanız, aynı `xdown-server` Rust binary'sini (ARM64 veya AMD64) **Oracle Cloud Always Free** VPS'e taşıyabilirsiniz:
- Aylık **10 TB ücretsiz çıkış (egress)** trafiği sunar (Azure'un 100 katı).
- Tek yapmanız gereken binary'yi, `index.html`, `app.js`, `style.css`, `download.svg`, `manifest.json`, `js/` klasörünü ve `deploy/xdown.service` dosyasını `/opt/xdown` altına kopyalamaktır.

### Performans Notu
- Eşzamanlı görev (`maxConcurrentTasks`) varsayılan **4** (maks **10**), global HTTP bağlantı limiti **32** ve FFmpeg aynı anda **1** işlem çalışacak şekilde 1 vCPU / 1 GB RAM için ayarlanmıştır.
- Gofile/Buzzheavier **Transfer Linki** özelliği hâlâ mevcuttur ancak sunucudan dosya yüklerken Azure egress kotasını harcar; yalnızca paylaşım linki gerektiğinde kullanmanız önerilir.

## 6. Otomatik Güncelleme (SSH'sız CI/CD)
`main` dalına her push'ta GitHub Actions (`.github/workflows/release-server.yml`) statik `x86_64-unknown-linux-musl` binary'yi derleyip web dosyalarıyla birlikte `server-latest` release etiketine yayınlar. Sunucu dışarıdan SSH açmadan bu release'i kendi çekip günceller (`settings.json` ve `downloads/` korunur):

```bash
sudo curl -fsSL https://raw.githubusercontent.com/ugurbagkuran/xdown/main/deploy/auto-update.sh -o /opt/xdown/auto-update.sh
sudo chmod +x /opt/xdown/auto-update.sh
sudo curl -fsSL https://raw.githubusercontent.com/ugurbagkuran/xdown/main/deploy/xdown-updater.service -o /etc/systemd/system/xdown-updater.service
sudo curl -fsSL https://raw.githubusercontent.com/ugurbagkuran/xdown/main/deploy/xdown-updater.timer -o /etc/systemd/system/xdown-updater.timer
sudo systemctl daemon-reload
sudo systemctl enable --now xdown-updater.timer
sudo /opt/xdown/auto-update.sh   # İlk güncellemeyi hemen test et
```

