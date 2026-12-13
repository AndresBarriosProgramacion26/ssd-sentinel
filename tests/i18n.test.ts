import { test } from "node:test";
import assert from "node:assert/strict";
import {
  resolveLangFromLocale,
  translateAlert,
  translateAppCategory,
  translateAppSource,
  translateDiagnosis,
  translateDiskType,
  translateForecast,
  translateHealthExplanation,
  translatePinpointLabel,
  translateSmartField,
  translateTierAnalysis,
  translateUpdateMessage,
} from "../src/i18n.ts";

const TURKISH = /[çğıöşüÇĞİÖŞÜ]/;
const noTurkish = (text: string) =>
  assert.ok(!TURKISH.test(text), `Turkish leaked into English text: ${text}`);

test("resolveLangFromLocale and translateDiskType normalize locales and unknown drive types", () => {
  assert.equal(resolveLangFromLocale("tr"), "tr");
  assert.equal(resolveLangFromLocale("tr-TR"), "tr");
  assert.equal(resolveLangFromLocale("tr_CY"), "tr");
  assert.equal(resolveLangFromLocale("en-US"), "en");
  assert.equal(resolveLangFromLocale("de"), "en");
  assert.equal(resolveLangFromLocale(""), "en");
  assert.equal(resolveLangFromLocale(null), "en");
  assert.equal(resolveLangFromLocale(undefined), "en");

  assert.equal(translateDiskType("Bilinmiyor", "en"), "Unknown");
  assert.equal(translateDiskType("Bilinmiyor", "tr"), "Bilinmiyor");
  assert.equal(translateDiskType("NVMe SSD", "en"), "NVMe SSD");
});

test("translateDiagnosis and translatePinpointLabel translate every verdict and status without Turkish leakage", () => {
  const clean = {
    verdict: "healthy",
    title: "Yüzey temiz",
    advice: "Sorun yok",
    unreadable: 0,
    weak: 0,
    slow: 0,
    dead_zones: 0,
    engine: "TR motor",
  };
  assert.equal(translateDiagnosis(clean, false, "tr").title, "Yüzey temiz");
  const cleanEn = translateDiagnosis(clean, false, "en");
  assert.equal(cleanEn.title, "Surface is clean");
  noTurkish(cleanEn.advice);

  const failingEn = translateDiagnosis(
    { ...clean, verdict: "failing", unreadable: 4, dead_zones: 2 },
    true,
    "en",
  );
  assert.equal(failingEn.title, "Drive is severely damaged");
  noTurkish(failingEn.advice);

  const ssdSlowEn = translateDiagnosis(
    { ...clean, verdict: "attention", slow: 5 },
    false,
    "en",
  );
  assert.equal(ssdSlowEn.title, "Slow-reading regions detected");
  noTurkish(ssdSlowEn.advice);

  const hddClusteredEn = translateDiagnosis(
    { ...clean, verdict: "repairable", unreadable: 2, dead_zones: 1 },
    true,
    "en",
  );
  assert.equal(hddClusteredEn.title, "Clustered damaged zones detected");
  noTurkish(hddClusteredEn.advice);

  const hddScatteredEn = translateDiagnosis(
    { ...clean, verdict: "repairable", unreadable: 1, weak: 3 },
    true,
    "en",
  );
  assert.equal(hddScatteredEn.title, "Repairable sectors detected");
  noTurkish(hddScatteredEn.advice);

  for (const label of ["Tazelendi", "Taşındı", "Zayıf sektör", "Custom text"]) {
    assert.equal(translatePinpointLabel(label, "tr"), label);
    noTurkish(translatePinpointLabel(label, "en"));
  }
});

test("translateForecast and translateTierAnalysis produce clean English across risk levels and drive classes", () => {
  const notReady = translateForecast({ ready: false, summary_tr: "Hazırlanıyor", advice_tr: "Bekle" }, false, "en");
  noTurkish(notReady.summary);
  noTurkish(notReady.advice);
  assert.equal(
    translateForecast({ ready: false, summary_tr: "Hazırlanıyor", advice_tr: "Bekle" }, false, "tr").summary,
    "Hazırlanıyor",
  );

  const critHdd = translateForecast(
    {
      ready: true,
      risk_level: "critical",
      pending_delta_7d: 3,
      uncorrectable_delta_7d: 2,
      reallocated_delta_7d: 6,
      estimated_remaining_years: 0.3,
    },
    true,
    "en",
  );
  assert.match(critHdd.summary, /^High risk detected:/);
  assert.ok(critHdd.advice.includes("Full Surface Scan"));
  noTurkish(critHdd.summary);
  noTurkish(critHdd.advice);

  const warnHot = translateForecast(
    {
      ready: true,
      risk_level: "warning",
      reallocated_delta_7d: 1,
      estimated_remaining_years: 1.5,
      temp_avg_7d: 58,
      daily_written_gb: 30,
    },
    false,
    "en",
  );
  assert.match(warnHot.summary, /^Trend requires attention:/);
  assert.ok(warnHot.advice.includes("airflow"));
  noTurkish(warnHot.summary);

  for (const fc of [
    { ready: true, risk_level: "ok", daily_written_gb: 20, estimated_remaining_years: 8 },
    { ready: true, risk_level: "ok", daily_written_gb: 20, estimated_remaining_years: null },
    { ready: true, risk_level: "ok", temp_avg_7d: 35 },
    { ready: true, risk_level: "ok" },
  ]) {
    const res = translateForecast(fc, false, "en");
    noTurkish(res.summary);
    noTurkish(res.advice);
  }

  const fmt = (n: unknown) => `${n} B`;
  for (const fill of [86, 66, 30]) {
    const ssdRes = translateTierAnalysis(
      {
        is_ssd: true,
        fill_percent: fill,
        slc_note_tr: "TR not",
        summary_tr: "TR özet",
        total_reclaimable_bytes: 1024,
        extreme_fragmented_count: 2,
        worst_extents: 80,
        letter: "C",
        candidates: [
          { id: "d1", is_dir: true, days_untouched: 45, category: "video", reason_tr: "TR" },
          { id: "f1", is_dir: false, days_untouched: 10, category: "archive", reason_tr: "TR" },
        ],
      },
      fmt,
      "en",
    );
    noTurkish(ssdRes.slcNote);
    noTurkish(ssdRes.summary);
    for (const reason of ssdRes.reasons.values()) noTurkish(reason);

    const hddRes = translateTierAnalysis(
      {
        is_ssd: false,
        fill_percent: fill,
        slc_note_tr: "TR not",
        summary_tr: "TR özet",
        total_reclaimable_bytes: 0,
        extreme_fragmented_count: 0,
        worst_extents: 0,
        letter: "D",
        candidates: [
          { id: "g1", is_dir: true, days_untouched: 0, category: "game", reason_tr: "TR" },
        ],
      },
      fmt,
      "en",
    );
    noTurkish(hddRes.slcNote);
    noTurkish(hddRes.summary);
    assert.ok(hddRes.reasons.get("g1")?.startsWith("Actively used today"));
  }
});

test("translateAlert, translateSmartField, and translateHealthExplanation handle all codes and fallbacks", () => {
  for (const code of [
    "critical",
    "unknown-health",
    "low-health",
    "temperature",
    "sata-link-bottleneck",
    "pcie-link-bottleneck",
    "alignment-4k",
    "media_errors",
    "num_err_log_entries",
    "space-D",
    "ata-5",
  ]) {
    const alert = { code, title: "TR başlık", detail: "TR detay" };
    const en = translateAlert(alert, "en");
    assert.notEqual(en.title, "TR başlık", `Expected ${code} title translation`);
    noTurkish(en.title);
    noTurkish(en.detail);
    assert.deepEqual(translateAlert(alert, "tr"), { title: "TR başlık", detail: "TR detay" });
  }
  const customAlert = { code: "custom-code", title: "Custom title", detail: "Custom detail" };
  assert.deepEqual(translateAlert(customAlert, "en"), { title: "Custom title", detail: "Custom detail" });

  const ata5 = translateSmartField(
    { id: "5", name: "TR ad", original: "Reallocated_Sector_Ct", description: "TR açıklama" },
    "en",
  );
  assert.equal(ata5.name, "Reallocated Sectors Count");
  noTurkish(ata5.description);

  const nvmeErr = translateSmartField(
    { id: "media_errors", name: "Medya Hataları", original: "", description: "TR açıklama" },
    "en",
  );
  noTurkish(nvmeErr.name);
  noTurkish(nvmeErr.description);

  const unknownNum = translateSmartField(
    { id: "250", name: "TR 250", original: "Vendor_Attr_250", description: "TR desc" },
    "en",
  );
  assert.equal(unknownNum.name, "Vendor_Attr_250");
  assert.ok(unknownNum.description.includes("Vendor-specific SMART attribute"));

  const unknownNvme = translateSmartField(
    { id: "vendor_hex", name: "TR hex", original: "", description: "TR desc" },
    "en",
  );
  assert.ok(unknownNvme.description.includes("NVMe/vendor field"));
  assert.equal(
    translateSmartField(
      { id: "5", name: "TR ad", original: "Reallocated", description: "TR" },
      "tr",
    ).name,
    "TR ad",
  );

  for (const disk of [
    { read_incomplete: true, health: { percent: 80, status: "warning", method: "hdd-strict-estimate", explanation: "TR" } },
    { health: { percent: 91, status: "ok", method: "nvme-remaining-endurance", explanation: "TR" } },
    { health: { percent: null, status: "critical", method: "nvme-remaining-endurance", explanation: "TR" } },
    { health: { percent: 85, status: "warning", method: "hdd-strict-estimate", explanation: "TR" } },
    { health: { percent: 85, status: "warning", method: "hdd-generic-core-estimate", explanation: "TR" } },
    { health: { percent: 75, status: "ok", method: "sata-ssd-wear-indicator", explanation: "TR" } },
    { health: { percent: null, status: "unknown", method: "unknown", explanation: "TR" } },
  ]) {
    const enExp = translateHealthExplanation(disk, "en");
    noTurkish(enExp);
    assert.equal(translateHealthExplanation(disk, "tr"), "TR");
  }
});

test("translateUpdateMessage, translateAppCategory, and translateAppSource translate all status paths", () => {
  assert.equal(
    translateUpdateMessage({ status: "unconfigured", message: "TR", message_en: "Direct EN" }, "en"),
    "Direct EN",
  );
  assert.equal(
    translateUpdateMessage({ status: "unconfigured", message: "TR" }, "tr"),
    "TR",
  );
  for (const status of ["unconfigured", "no_release", "update_available", "up_to_date"]) {
    const en = translateUpdateMessage({ status, latest: "2.0.0", message: "TR" }, "en");
    noTurkish(en);
    assert.notEqual(en, "TR");
  }
  assert.equal(translateUpdateMessage({ status: "other", message: "Fallback EN" }, "en"), "Fallback EN");

  assert.equal(translateAppCategory("  ", "tr"), "Uygulama");
  assert.equal(translateAppCategory("  ", "en"), "App");
  assert.equal(translateAppCategory("Oyun", "en"), "Game");
  noTurkish(translateAppSource("VSS Gölge Kopya", "en"));
});
