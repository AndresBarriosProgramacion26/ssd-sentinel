import { icon } from "../icons.ts";
import { L, getLang, localeTag, translateSmartField } from "../i18n.ts";
import type { AppState, Disk } from "../types";
import { compareRaw, escape as e, hasNormalizedSmart } from "../ui.ts";
import { empty, fmt, heading, pill, statusText } from "./helpers.ts";

export interface SmartViewProps {
  disk: Disk;
  state: AppState | null;
  search: string;
  filter: string;
  sort: string;
  field: string;
  advanced: boolean;
}

export function smartView(props: SmartViewProps): string {
  const { disk: d, state, search, filter, sort, field, advanced } = props;
  const lang = getLang();
  const q = search.toLocaleLowerCase(localeTag(lang));
  const translated = d.smart.map((r) => {
    const t = translateSmartField(r, lang);
    return { r, tName: t.name, tDesc: t.description };
  });
  const rows = translated.filter(
    ({ r, tName }) =>
      (filter === "all" || r.level !== "ok") &&
      `${tName} ${r.name} ${r.original} ${r.id} ${r.raw}`
        .toLocaleLowerCase(localeTag(lang))
        .includes(q),
  );
  if (sort === "raw-desc") rows.sort((a, b) => compareRaw(b.r.raw, a.r.raw, lang));
  if (sort === "raw-asc") rows.sort((a, b) => compareRaw(a.r.raw, b.r.raw, lang));
  const activeEntry = rows.find(({ r }) => r.id === field) ?? rows[0];
  const noMatches = L("Aramanızla eşleşen alan bulunamadı.", "No matching SMART attributes found.");
  const hasNormalized = hasNormalizedSmart(d.smart);
  const showAdv = advanced && hasNormalized;
  const rawDirection = sort === "raw-desc" ? "descending" : sort === "raw-asc" ? "ascending" : "";
  const rawSort = rawDirection ? ' aria-sort="' + rawDirection + '"' : "";
  const rawArrow = rawDirection === "descending" ? "↓" : rawDirection === "ascending" ? "↑" : "↕";
  return `${heading(d, L("TEKNİK GÖRÜNÜM", "TELEMETRY"), L("SMART verileri", "SMART attributes"), L("Her ölçümün anlamı, ham değeri ve takip etmeniz gereken değişiklikler.", "Raw hardware counters, threshold details, and attribute explanations."), "", state?.updated_at)}
  <div class="smart-layout"><article class="card smart-card"><div class="table-tools"><label class="search-field">${icon("search")}<input id="smart-search" type="search" placeholder="${L("Alan adı, ID veya ham değer ara…", "Search attribute name, ID, or raw value…")}" value="${e(search)}" aria-label="${L("SMART alanlarında ara", "Search SMART attributes")}"></label><select id="smart-filter" aria-label="${L("SMART durum filtresi", "SMART level filter")}"><option value="all" ${filter === "all" ? "selected" : ""}>${L("Tüm alanlar", "All attributes")}</option><option value="warnings" ${filter !== "all" ? "selected" : ""}>${L("Uyarı ve bilgiler", "Warnings & notices")}</option></select>${hasNormalized ? `<button class="button compact ${advanced ? "toggled" : ""}" data-action="advanced">${icon("settings")}${L("Gelişmiş", "Advanced")}</button>` : ""}</div><div class="table-wrap"><table class="smart-table"><thead><tr><th>${L("Durum", "Status")}</th><th>${L("SMART alanı", "SMART attribute")}</th><th scope="col"${rawSort}><button type="button" id="smart-raw-sort" data-action="sort-raw">${L("Ham değer", "Raw value")} <span aria-hidden="true">${rawArrow}</span></button></th>${showAdv ? `<th>${L("Güncel", "Current")}</th><th>${L("En kötü", "Worst")}</th><th>${L("Eşik", "Thresh")}</th>` : ""}</tr></thead><tbody>${rows.map(({ r, tName }) => `<tr class="${activeEntry?.r.id === r.id ? "highlighted" : ""}"><td><i class="dot ${r.level}"></i><span class="sr-only">${e(statusText(r.level))}</span></td><td><button type="button" data-field="${e(r.id)}"><strong>${e(tName)}</strong><small>${e(r.id)} <span>·</span> ${e(r.original)}</small></button></td><td class="mono raw">${e(r.raw)}</td>${showAdv ? `<td class="mono">${fmt(r.value)}</td><td class="mono">${fmt(r.worst)}</td><td class="mono">${fmt(r.threshold)}</td>` : ""}</tr>`).join("") || `<tr><td colspan="${showAdv ? 6 : 3}">${noMatches}</td></tr>`}</tbody></table></div><footer class="table-footer"><span>${rows.length} / ${d.smart.length} ${L("alan", "attributes")}</span><span>${hasNormalized ? L("Ham sayılar kayıpsız gösterilir", "Raw hardware values shown unrounded") : L("NVMe ham sayaçları (normalize eşik kullanılmaz)", "NVMe raw counters (no normalized thresholds)")}</span></footer></article><aside class="smart-inspector card">${activeEntry ? `<div class="inspector-icon">${icon("info")}</div><div class="eyebrow">${L("ALAN AÇIKLAMASI", "ATTRIBUTE DETAIL")}</div><h2>${e(activeEntry.tName)}</h2><p>${e(activeEntry.tDesc)}</p><dl><dt>${L("Ham değer", "Raw value")}</dt><dd class="mono">${e(activeEntry.r.raw)}</dd><dt>${L("Alan kimliği", "Attribute ID")}</dt><dd class="mono">${e(activeEntry.r.id)}</dd><dt>${L("Durum", "Status")}</dt><dd>${pill(statusText(activeEntry.r.level), activeEntry.r.level)}</dd></dl><div class="tip">${icon("shield")}${L("Bir sayacın geçmiş toplamı, yeni bir arıza oluştuğu anlamına gelmez. Değişimleri geçmişten izleyin.", "A historical counter total does not always indicate new damage. Watch trends over time in History.")}</div>` : d.smart.length ? empty(noMatches, L("Aramayı veya durum filtresini değiştirin.", "Change the search or status filter.")) : empty(L("SMART alanı yok", "No SMART attributes"), L("Aygıt veri bildirmedi.", "The device reported no SMART rows."))}</aside></div>`;
}
