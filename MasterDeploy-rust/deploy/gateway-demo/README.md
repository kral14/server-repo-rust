# MasterGateway sınaq mühiti

Yalnız 152.70.30.102 serverində işləyir. Panel ünvanı https://152.70.30.102/, sınaq ünvanı https://demo.152-70-30-102.sslip.io/ . Sınaq domeni üçüncü tərəf DNS xidmətindən asılıdır. IP ünvanı açıqdır.

## İdarəetmə

Modullar → MasterGateway bölməsində “Yayımı dayandır” və “HTTPS ilə yayımla” yalnız bu sınaq saytına təsir edir. Modulu söndürmək yerli portları da bağlayır. Modul yenidən aktivləşdikdə əvvəlki yayım seçimi saxlanır. Adi layihə ekranındakı yerli portlar avtomatik olaraq internetə açılmır.

“Yenilə” hər iki xidmətdə /health sorğusu edir. Sayğac son MasterDeploy başlanğıcından bəri icazə verilən sorğuları göstərir. Uğurlu cavabların və ya ötürülən baytların sayını ölçmür.

## Yenidən yerləşdirmə

- MasterDeploy üçün həmişə -v /data/masterdeploy:/app/data və -v /data/mdwg/control:/run/mdwg:ro saxla. Panel 127.0.0.1:3000 ilə məhdudlaşır.
- md-vpn şəbəkəsində masterdeploy 172.18.0.3, mdhttps 172.18.0.10 olmalıdır. MASTERDEPLOY_TRUST_PROXY=1 və MASTERDEPLOY_TRUSTED_PROXIES=172.18.0.10 saxlanır.
- Hər iki konteyner əlavə olaraq md-demo daxili Docker şəbəkəsinə (172.29.152.0/24) qoşulur. MD_DEMO_HOST=demo.152-70-30-102.sslip.io, MD_DEMO_PRIMARY=172.29.152.11:8080, MD_DEMO_BACKUP=172.29.152.12:8080. Bunlar monitorinq üçündür. Yönləndirmə üçün demo.conf ünvanlarını da uyğunlaşdır.
- md-demo-11 və md-demo-12 eyni VM-də ayrıca Nginx konteynerləridir. Hər biri 32 MiB limitlə işləyir. Host portu yoxdur. index.html-də SERVICE müvafiq olaraq Əsas və Ehtiyat ilə əvəz olunur. default.conf yalnız sınaq konteynerlərinə aiddir.
- demo.conf serverdə /data/mdhttps/panel.conf sonuna əlavə olunub. Quraşdırmadan əvvəlki panel konfiqurasiyası /data/md-demo/panel-original.conf ünvanındadır. Certbot yenilənmə taymeri masterdeploy-renew.timer adlanır.
- Sınaq üçün GET və HEAD qəbul edilir. API, yazma sorğuları və istifadəçi məlumatları bu saytda yayımlanmır. Avtomatik keçid xidmət dayanmasını əhatə edir. VM və ya MasterDeploy dayanarsa, bu ünvan da əlçatmaz olacaq.

## Yoxlama

tests/gateway_https_browser.cjs yalnız boş müvəqqəti test bazası, 127.0.0.1:15304, MD_DEMO_HOST=demo.invalid, testə aid etibarlı proksi IP-si, TEST_BOOTSTRAP, CHROME_PATH və PUPPETEER_PATH ilə işlədilir. Canlı admin hesabı istifadə edilmir.

Xarici sınaqda əsas konteyner dayandırıldı, ehtiyatdan HTTPS cavabı alındı və əsas konteyner bərpa edildi. Panelin ayrıca 2FA yoxlaması saxlanılıb. StaffTime, Koyeb, digər serverlər və Cloudflare dəyişdirilməyib.
