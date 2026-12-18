use serde_json::Value;

use super::{find_unique_attr, unsigned};

pub(super) fn ata_field(id: u64) -> (&'static str, &'static str) {
    match id {
        1 => (
            "Okuma hata oranı",
            "Üreticiye özgü oran/sayaç. Ham sayı tek başına bozuk sektör sayısı değildir.",
        ),
        3 => (
            "Motorun başlama süresi",
            "HDD motorunun çalışma hızına ulaşma süresi. Birim üreticiye bağlıdır.",
        ),
        4 => (
            "Başlatma / durdurma",
            "Disk motorunun başlatılıp durdurulma sayısı.",
        ),
        5 => (
            "Yeniden eşlenen sektör",
            "Yedek alanla değiştirilen sektörler. Artış takip edilmelidir.",
        ),
        7 => (
            "Konumlandırma hata oranı",
            "Kafa konumlandırma ölçümü; ham kodlama üreticiye özgü olabilir.",
        ),
        9 => (
            "Çalışma süresi",
            "Ham zaman birimi modele bağlıdır; özet smartctl tarafından çözülen saati kullanır.",
        ),
        10 => (
            "Motor başlatma tekrarı",
            "İlk denemede başlayamayan motor olayları; güç beslemesiyle ilişkili olabilir.",
        ),
        12 => ("Açılma sayısı", "Aygıtın güç döngüsü sayısı."),
        184 => (
            "Uçtan uca veri hatası",
            "Veri yolundaki bütünlük kontrolü hataları.",
        ),
        187 => (
            "Düzeltilemeyen hata",
            "Ana sisteme bildirilen düzeltilemeyen veri/komut hataları.",
        ),
        188 => (
            "Komut zaman aşımı",
            "Tamamlanamayan komutlar; ham alan birden fazla sayaç içerebilir.",
        ),
        190 | 194 => (
            "Disk sıcaklığı",
            "Üretici sıcaklık alanı; geçmiş min/max değerlerini de içerebilir.",
        ),
        191 => ("Sarsıntı olayı", "Algılanan mekanik şok ve titreşimler."),
        192 => (
            "Güç kesilmesinde park",
            "Beklenmeyen kapanmada park olayları; SSD anlamı modele bağlıdır.",
        ),
        193 => (
            "Yükleme / park döngüsü",
            "HDD kafalarının yüklenip park edilme sayısı.",
        ),
        196 => (
            "Yeniden eşleme olayı",
            "Yeniden eşleme denemelerinin sayısı; sektör sayısıyla aynı olmayabilir.",
        ),
        197 => (
            "Bekleyen sektör",
            "Kararsız okunabilen sektörler. Önce önemli verilerin yedeğini doğrulayın.",
        ),
        198 => (
            "Düzeltilemeyen sektör",
            "Çevrimdışı kontrolde düzeltilemeyen alanlar; veri bütünlüğü riski.",
        ),
        199 => (
            "Bağlantı CRC hatası",
            "SATA kablosu/veri yolu aktarım hataları. Disk yüzeyi hatası değildir.",
        ),
        169 => (
            "Kalan ömür yüzdesi",
            "Üretici SATA SSD kalan ömür göstergesi.",
        ),
        173 => (
            "Aşınma dengeleme sayacı",
            "NAND bloklarının ortalama/maksimum silme döngüsü ve kalan ömür yüzdesi.",
        ),
        177 => (
            "Aşınma dengeleme (Samsung)",
            "NAND silme döngüsü ve kalan blok dayanımı.",
        ),
        202 | 231 | 233 => (
            "Üretici ömür göstergesi",
            "SSD kalan dayanım yüzdesi veya üretici ömür alanı; adı sıcaklık olan 231 alanları ömür sayılmaz.",
        ),
        241 => (
            "Toplam yazma sayacı",
            "Birim üreticiye bağlıdır; model kanıtı olmadan TB dönüşümü yapılmaz.",
        ),
        242 => (
            "Toplam okuma sayacı",
            "Birim üreticiye bağlıdır; model kanıtı olmadan TB dönüşümü yapılmaz.",
        ),
        _ => (
            "",
            "Üreticiye özgü SMART alanı; model doğrulaması olmadan sağlık cezası çıkarılmaz.",
        ),
    }
}

pub(super) fn nvme_field(key: &str) -> (&str, &str) {
    match key {
        "critical_warning" => ("Kritik uyarılar", "Bit maskesi: yedek alan, sıcaklık, güvenilirlik, salt okunur durum ve kalıcı bellek."),
        "temperature" => ("Bileşik sıcaklık", "Denetleyicinin bildirdiği ana sıcaklık, °C."),
        "available_spare" => ("Kullanılabilir yedek alan", "Kalan yedek kapasite yüzdesi; eşikle karşılaştırılır."),
        "available_spare_threshold" => ("Yedek alan eşiği", "Yedek kapasite bu yüzdenin altına düşerse kritik durum oluşur."),
        "percentage_used" => ("Tüketilen dayanım", "Üretici tahmini; %100'ü aşabilir. Kesin arıza tarihi değildir."),
        "data_units_read" => ("Okunan veri birimi", "Ömür boyu host okuması. Bir NVMe birimi 512.000 byte."),
        "data_units_written" => ("Yazılan veri birimi", "Ömür boyu host yazması; fiziksel NAND yazması değildir. Birim 512.000 byte."),
        "host_reads" => ("Okuma komutu", "Tamamlanan ana sistem okuma komutları."),
        "host_writes" => ("Yazma komutu", "Tamamlanan ana sistem yazma komutları."),
        "controller_busy_time" => ("Denetleyici meşgul süresi", "I/O komutlarıyla meşgul geçen toplam dakika."),
        "power_cycles" => ("Güç döngüsü", "Aygıtın açılma sayısı."),
        "power_on_hours" => ("Çalışma süresi", "Güç açık geçen toplam saat."),
        "unsafe_shutdowns" => ("Güvensiz kapanma", "Düzenli kapanma bildirimi alınmadan güç kesilmesi. Tek başına veri kaybı kanıtı değil."),
        "media_errors" => ("Medya / veri bütünlüğü hatası", "Düzeltilemeyen veri bütünlüğü olayları; artış varsa yedek ve inceleme öncelikli."),
        "num_err_log_entries" => ("Hata günlüğü kaydı", "Geçersiz/desteklenmeyen komutlar da sayılır. Bozuk sektör sayısı değildir."),
        "warning_temp_time" => ("Sıcaklık uyarısında süre", "Uyarı sıcaklığı üzerinde geçen toplam dakika."),
        "critical_comp_time" => ("Kritik sıcaklıkta süre", "Kritik sıcaklık üzerinde geçen toplam dakika."),
        _ => (key, "NVMe/üretici alanı; bu sürümde özel yorumu bulunmuyor."),
    }
}

pub(super) fn sata_stat_sectors(s: &Value, target: &str) -> Option<String> {
    let pages = s.pointer("/ata_device_statistics/pages")?.as_array()?;
    let sector_bytes = s["logical_block_size"]
        .as_u64()
        .filter(|&size| size > 0)
        .unwrap_or(512);
    for page in pages {
        if let Some(table) = page["table"].as_array() {
            for row in table {
                if row["name"].as_str() == Some(target) {
                    if let Some(n) = unsigned(&row["value"]).and_then(|v| v.parse::<u128>().ok()) {
                        return n
                            .checked_mul(u128::from(sector_bytes))
                            .map(|v| v.to_string());
                    }
                }
            }
        }
    }
    None
}

pub(super) fn sata_attr_bytes(s: &Value, id: u64) -> Option<String> {
    let rows = s.pointer("/ata_smart_attributes/table")?.as_array()?;
    let row = find_unique_attr(rows, id)?;
    let raw = unsigned(&row["raw"]["value"])?.parse::<u128>().ok()?;
    let name = row["name"].as_str().unwrap_or("").to_ascii_lowercase();
    let unit = if name.contains("lba") {
        512
    } else if name.contains("32mib") {
        33_554_432
    } else if name.contains("gib") {
        1_073_741_824
    } else {
        return None;
    };
    raw.checked_mul(unit).map(|v| v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sata_stat_sectors_defaults_to_512_without_block_size() {
        let snap = json!({
            "ata_device_statistics": {
                "pages": [{
                    "table": [
                        { "name": "Logical Sectors Written", "value": 1000 },
                        { "name": "Logical Sectors Read", "value": 250 }
                    ]
                }]
            }
        });
        assert_eq!(
            sata_stat_sectors(&snap, "Logical Sectors Written").as_deref(),
            Some("512000")
        );
        assert_eq!(
            sata_stat_sectors(&snap, "Logical Sectors Read").as_deref(),
            Some("128000")
        );
        assert_eq!(sata_stat_sectors(&snap, "Missing Metric"), None);
    }

    #[test]
    fn sata_stat_sectors_uses_logical_not_physical_block_size() {
        let mut snap = json!({
            "physical_block_size": 4096,
            "ata_device_statistics": {
                "pages": [{"table": [
                    {"name": "Logical Sectors Written", "value": 1000},
                    {"name": "Logical Sectors Read", "value": 250}
                ]}]
            }
        });
        for (logical, written, read) in [(4096, "4096000", "1024000"), (512, "512000", "128000")] {
            snap["logical_block_size"] = json!(logical);
            assert_eq!(
                sata_stat_sectors(&snap, "Logical Sectors Written").as_deref(),
                Some(written)
            );
            assert_eq!(
                sata_stat_sectors(&snap, "Logical Sectors Read").as_deref(),
                Some(read)
            );
        }
    }

    #[test]
    fn sata_attr_bytes_scales_lba_32mib_and_gib_units() {
        let snap = json!({
            "ata_smart_attributes": {
                "table": [
                    { "id": 241, "name": "Total_LBAs_Written", "raw": { "value": 100 } },
                    { "id": 242, "name": "Host_Reads_32MiB", "raw": { "value": 2 } },
                    { "id": 243, "name": "Total_Writes_GiB", "raw": { "value": 3 } },
                    { "id": 244, "name": "Vendor_Unknown_Unit", "raw": { "value": 9 } }
                ]
            }
        });
        assert_eq!(sata_attr_bytes(&snap, 241).as_deref(), Some("51200"));
        assert_eq!(sata_attr_bytes(&snap, 242).as_deref(), Some("67108864"));
        assert_eq!(sata_attr_bytes(&snap, 243).as_deref(), Some("3221225472"));
        assert_eq!(sata_attr_bytes(&snap, 244), None);
    }

    #[test]
    fn ata_and_nvme_fields_return_known_descriptions_and_safe_fallbacks() {
        assert_eq!(ata_field(5).0, "Yeniden eşlenen sektör");
        assert_eq!(ata_field(9999).0, "");
        assert_eq!(nvme_field("percentage_used").0, "Tüketilen dayanım");
        assert_eq!(nvme_field("vendor_custom").0, "vendor_custom");
    }
}
