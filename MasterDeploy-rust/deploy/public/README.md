# MasterGateway — 152-ci VM-də HTTPS yayımı

Modullar → MasterGateway → İctimai HTTPS bölməsindən əsas layihəni seç. Alternativ olaraq Layihələr → layihə → Ümumi → MasterGateway daxilində həmin layihə avtomatik seçilir. Ünvan 3–32 simvol, kiçik latın hərfi ilə başlanan hərf, rəqəm və defislər olmalıdır. Ehtiyat layihə könüllüdür. Yoxlama yolu üçün HTTP GET ilə təhlükəsiz oxunan ünvan seç. Yayımdan sonra TLS sertifikatı hazırlanarkən “Yenilə” ilə vəziyyəti yoxla. “Dayandır” marşrutu silir, tətbiq və sertifikat qalır.

## Uzaq serverlər

1. Serverlər bölməsində serveri əlavə et, SSH host açarının izini müstəqil mənbədən yoxlayıb təsdiqlə. İstifadəçi parolsuz sudo ilə docker port əmrini işlədə bilməlidir. SSH TCP forwarding aktiv olmalıdır.
2. Docker-də istifadə olunan ad və TCP portu MasterDeploy layihəsi ilə uyğun olmalıdır. Gateway 127.0.0.1:port və ya 0.0.0.0:port ünvanında dərc olunmuş konteyneri yoxlayır. Uzaq serverdə port 3000 də qəbul olunur. Hazırkı tunel sistemində serverin IP ünvanı tələb olunur.
3. Layihələr → Ümumi → Gateway qoş. Layihə seçilir, ünvanın əvvəlini yaz, yoxlama yolunu seç və yayımı təsdiqlə. StaffTime üçün yol /, versiya yoxlaması /version. Yalnız eyni API müqaviləli ehtiyat layihəni seç.
4. Gateway hər aktiv uzaq tətbiq üçün bir SSH bağlantısı saxlayır. Hər 15 saniyədə konteynerin portu yoxlanır. Uğursuz bağlantı üçün 15 saniyə fasilə var. Son marşrut silinəndə bağlantı növbəti sinxronlaşdırmada bağlanır. Dayandırmaq mövcud Docker portunu və buludun şəbəkə qaydalarını dəyişmir.
5. GATEWAY_SECRET parametrini yalnız bu başlığı gözləyən tətbiqin ENV sahəsinə daxil et. Hər upstream öz X-Gateway-Secret başlığını alır. Müştəridən gələn eyniadlı başlıq silinir. Sertifikat kataloqundakı public-routes/active.conf faylına məxfi məlumat kimi yanaş. Faylı və nginx -T çıxışını hesabatlara daxil etmə.

## 152-ci serverdə xidmət

controller.py, remote.py və site.template faylları /data/mdpublic/ qovluğunda yerləşir. mdpublic.service systemd vahididir. Nginx konteynerində /data/mdhttps qovluğu /etc/letsencrypt kimi görünür. Nginx worker GID 101 üçün /data/mdhttps və /data/mdhttps/tunnels root:101, 0710, socket faylları 0660, public-routes 0700, active.conf 0600 olmalıdır. SSH private key yalnız müvəqqəti məhdud icazəli fayldadır. Bu xidməti başqa quraşdırmada işlədərkən GID və proksi IP-lərini uyğunlaşdır. Public HTTPS müstəqil olaraq 152-ci VM-dən və sslip.io DNS-dən asılıdır.

Yeniləmədən əvvəlki panel konteyneri masterdeploy-before-remote, konfiqurasiya və SQLite nüsxəsi /data/mdpublic/before-remote altındadır. Köhnə bazanı avtomatik bərpa etmə.

## Əhatə

- 152.70.30.102 üçün MD_PUBLIC_SUFFIX=152-70-30-102.sslip.io. Bu xarici DNS xidmətidir. Ünvan VM-in IP-sini göstərir. Sertifikat adları ictimai olur. İlk sertifikat və yenilənmə üçün port 80 lazımdır.
- Yerli tətbiqlər üçün local, localhost və 127.0.0.1 nəzərdə tutulur. Docker konteyneri və tətbiqin adı eyni olmalıdır. TCP portları eyni olmalı, 1024–65535 aralığında olmalıdır. 2375, 2376, 3000 və 51820 ayrılıb. 172.18.0.1:port:port seçimi üstün tutulur. 0.0.0.0 ilə yayımlanmış portlar birbaşa da açıq qala bilər. HTTPS yayımını dayandırmaq həmin portu bağlamır.
- @sample1 və @sample2 daxili sınaq xidmətləridir. sample-one və sample-two onları əks ardıcıllıqla istifadə edir. Demo səhifəsindəki “Əsas” və “Ehtiyat” yazıları sabit konteyner adlarıdır.
- GET və HEAD üçün bağlantı xətası, timeout, 502, 503 və 504 hallarında ehtiyata keçid var. Digər metodlar yalnız əsas ünvana gedir. Yoxlama yolunun HTTP kodu monitorinq üçündür. Göstərilən trafik Docker jurnalının son 1500 sətri üzrə cavab gövdəsi baytları, sorğu sayı və ən son 8 xəta kodudur. Uzunmüddətli statistika saxlanmır.
- MasterDeploy özü dayanarsa giriş yoxlaması alınmır. Hər iki sınaq xidməti eyni VM-dədir. Uzaq server, Koyeb və Cloudflare üzərində dəyişiklik yoxdur.

## İşlək mühit

MasterDeploy image masterdeploy:public152. Həmişə -v /data/masterdeploy:/app/data saxla. Əlavə mount-lar /data/mdpublic/report:/run/mdpublic:ro və /data/mdwg/control:/run/mdwg:ro. Şəbəkə və proksi parametrləri əvvəlki gateway-demo/README.md ilə eynidir. İctimai marşrutlar gateway_public cədvəlindədir. mdhttps Nginx panel.conf sonuna include.conf əlavə edilib. mdpublic.service hostda /data/mdpublic/controller.py ilə 5 saniyə intervalla SQLite-dan yalnız oxuyur. Nginx üçün /data/mdhttps/public-routes/active.conf yaradır. Konfiqurasiya nginx -t uğurlu olduqda yenidən yüklənir. Yeni sertifikatlar Certbot standalone, yenilənmələr masterdeploy-renew.timer vasitəsilə idarə edilir. Geri dönüş üçün əvvəlki panel /data/mdpublic/panel-original.conf, baza /data/masterdeploy/before-public.db, əvvəlki konteyner masterdeploy-before-public. Bazanı avtomatik geri qaytarma.

## Sınaqlar

cargo test --offline --locked. tests/public_gateway_browser.cjs yalnız müvəqqəti, təmiz test bazası üçündür. 127.0.0.1:15304, MD_DEMO_HOST=demo.invalid, test proksi IP-si, TEST_BOOTSTRAP, CHROME_PATH, PUPPETEER_PATH və /run/mdpublic/status.json daxilində cari Unix time, suffix və boş routes obyekti tələb olunur.
