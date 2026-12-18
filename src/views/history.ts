import { icon } from "../icons.ts";
import { L, getLang, translateEventMessage } from "../i18n.ts";
import type { AppState, Disk, Event, History } from "../types";
import { escape as e } from "../ui.ts";
import { chart, createDateFormatter, date, empty, heading, pill } from "./helpers.ts";

export interface HistoryViewProps {
  disk: Disk;
  state: AppState | null;
  history: History[];
  events: Event[];
}

export function historyView(props: HistoryViewProps): string {
  const { disk: d, state, history, events } = props;
  const lang = getLang();
  const formatter = events.length ? createDateFormatter(lang) : undefined;
  return `${heading(d, L("ZAMAN İÇİNDE", "OVER TIME", lang), L("Disk geçmişi ve olaylar", "Drive history & events", lang), L("İlk gözlem başlangıç değeridir. Sonraki sayaç artışları ayrıca işaretlenir.", "Initial readings set the baseline; subsequent counter changes are logged as events.", lang), "", state?.updated_at)}
    <div class="two-columns"><article class="card"><div class="section-title"><div><h2>${L("Sağlık / dayanım", "Health / endurance", lang)}</h2><p>${L("Gerçek yerel ölçümler", "Local recorded samples", lang)}</p></div>${pill(`${history.length} ${L("ölçüm", "samples", lang)}`)}</div>${chart(
      history.map((h) => h.health_percent),
      "var(--accent)",
      L("Sağlık yüzdesi geçmişi", "Health percentage history", lang),
    )}<div class="chart-footer"><span>${date(history[0]?.time, formatter)}</span><span>${date(history.at(-1)?.time, formatter)}</span></div></article><article class="card"><div class="section-title"><div><h2>${L("Sıcaklık", "Temperature", lang)}</h2><p>${L("Aygıtın bildirdiği değerler", "Vendor sensor history", lang)}</p></div>${pill("°C")}</div>${chart(
      history.map((h) => h.temperature_c),
      "var(--blue)",
      L("Sıcaklık geçmişi", "Temperature history", lang),
    )}<div class="chart-footer"><span>${history.length < 2 ? L("Eğilim için daha fazla örnek gerekli", "Collect more samples for trends", lang) : L("Kaydedilmiş ölçüm zamanları", "Recorded sample timestamps", lang)}</span></div></article></div>
    <article class="card event-card"><div class="section-title"><div><h2>${L("Olay günlüğü", "Event log", lang)}</h2><p>${L("Son 200 olay", "Latest 200 events", lang)} · ${state?.source === "replay" ? L("kayıt kaynağı", "snapshot replay", lang) : L("canlı kaynak", "live telemetry", lang)}</p></div><span class="small-count">${events.length}</span></div>${events.length ? events.map((ev) => `<div class="event-row"><span class="event-icon ${ev.level}">${icon(ev.level === "info" ? "info" : "alert")}</span><div><strong>${e(translateEventMessage(ev, lang))}</strong><small>${e(ev.code)}</small></div><time>${date(ev.time, formatter)}</time></div>`).join("") : empty(L("Henüz yeni bir olay yok", "No events recorded yet", lang), L("İlk okuma geçmiş sayacınızı başlangıç kabul eder; eski hatalar yeni olay olarak bildirilmez.", "First scan captures your baseline counters; only new threshold changes appear here.", lang), "history")}</article>`;
}
