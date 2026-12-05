// "Auto-sort": while the app runs, new files in Downloads (and the Desktop, if asked) move into
// folders by type. Rules per type: sort or leave, default folder or the user's own one.
import { FolderOpen, RotateCcw, Sparkles } from "lucide-react";
import { useEffect, useState } from "react";
import { ErrorState, SkeletonRows, Spinner, Tabs, Toggle, notify } from "../../components/ui";
import { fmt, useLang, useT } from "../../i18n";
import { localeOf } from "../../lib/format";
import { api, errorText, pickPath, subscribe } from "../../lib/api";
import { useStore } from "../../lib/store";
import { SORT_CATS, type AutoSortOptions, type AutoSortState, type SortCat } from "../../lib/types";

const DELAYS = ["0", "60", "1440", "10080"] as const;

export function AutoSort() {
  const t = useT();
  const lang = useLang();
  const a = t.disk.autosort;
  const navigate = useStore((s) => s.navigate);
  const [st, setSt] = useState<AutoSortState | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [running, setRunning] = useState(false);

  const load = () => {
    setError(null);
    api.autosortGet().then(setSt, (e) => setError(errorText(e)));
  };
  useEffect(() => {
    load();
    return subscribe("autosort://changed", load);
  }, []);

  if (error) return <ErrorState error={error} onRetry={load} />;
  if (!st) return <SkeletonRows rows={5} />;
  const o = st.options;

  const save = async (patch: Partial<AutoSortOptions>) => {
    setSaving(true);
    try {
      setSt(await api.autosortSet({ ...o, ...patch }));
    } catch (e) {
      notify.err(e);
    } finally {
      setSaving(false);
    }
  };

  const runNow = async () => {
    setRunning(true);
    try {
      const s = await api.autosortRun();
      setSt(s);
      if (s.lastMoved > 0) notify.ok(fmt(a.moved, { n: s.lastMoved }));
      else notify.ok(a.nothing);
    } catch (e) {
      notify.err(e);
    } finally {
      setRunning(false);
    }
  };

  const chooseDir = async (cat: SortCat) => {
    const p = await pickPath({ directory: true });
    if (p) await save({ dirs: { ...o.dirs, [cat]: p } });
  };
  const resetDir = (cat: SortCat) => {
    const dirs = { ...o.dirs };
    delete dirs[cat];
    void save({ dirs });
  };
  const setCat = (cat: SortCat, on: boolean) =>
    void save({ off: on ? o.off.filter((c) => c !== cat) : [...o.off, cat] });

  const dim = { opacity: o.enabled ? 1 : 0.5 };
  const lastRun = st.lastRun
    ? new Date(st.lastRun * 1000).toLocaleString(localeOf(lang), { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" })
    : null;

  return (
    <>
      <section className="card flush">
        <div className="setting-row">
          <div className="setting-text">
            <div className="setting-title row" style={{ gap: 8 }}>
              <Sparkles size={16} />
              {a.title}
            </div>
            <div className="setting-desc">{a.desc}</div>
          </div>
          <Toggle checked={o.enabled} disabled={saving} label={a.title} onChange={(v) => void save({ enabled: v })} />
        </div>
        <div className="setting-row" style={dim}>
          <div className="setting-text">
            <div className="setting-title">{a.downloads}</div>
            <div className="setting-desc truncate" title={st.downloadsPath}>{st.downloadsPath}</div>
          </div>
          <Toggle checked={o.downloads} disabled={saving} label={a.downloads} onChange={(v) => void save({ downloads: v })} />
        </div>
        <div className="setting-row" style={dim}>
          <div className="setting-text">
            <div className="setting-title">{a.desktop}</div>
            <div className="setting-desc">{a.desktopDesc}</div>
          </div>
          <Toggle checked={o.desktop} disabled={saving} label={a.desktop} onChange={(v) => void save({ desktop: v })} />
        </div>
        <div className="setting-row" style={dim}>
          <div className="setting-text">
            <div className="setting-title">{a.delay}</div>
            <div className="setting-desc">{a.delayDesc}</div>
          </div>
          <Tabs
            value={String(o.delay) as (typeof DELAYS)[number]}
            onChange={(v) => void save({ delay: Number(v) })}
            items={DELAYS.map((d, i) => ({ id: d, label: a.delays[i] }))}
          />
        </div>
        <div className="setting-row" style={dim}>
          <div className="setting-text">
            <div className="setting-title">{a.rename}</div>
            <div className="setting-desc">{a.renameDesc}</div>
          </div>
          <Toggle checked={o.rename} disabled={saving} label={a.rename} onChange={(v) => void save({ rename: v })} />
        </div>
      </section>

      <div className="section-title">{a.rules}</div>
      <section className="card flush" style={dim}>
        <div className="list">
          {SORT_CATS.map((cat) => {
            const on = !o.off.includes(cat);
            const dir = o.dirs[cat];
            const label = t.disk.cat[cat];
            return (
              <div key={cat} className="list-row">
                <div className="cell-main">
                  <div className="cell-title">{label}</div>
                  <div className="cell-sub truncate" title={dir}>
                    {!on ? a.left : dir ? dir : fmt(a.defaultDir, { name: label })}
                  </div>
                </div>
                {dir ? (
                  <button className="icon-btn" aria-label={a.reset} title={a.reset} disabled={saving} onClick={() => resetDir(cat)}>
                    <RotateCcw size={15} />
                  </button>
                ) : null}
                <button className="btn btn-ghost sm" disabled={saving || !on} onClick={() => void chooseDir(cat)}>
                  <FolderOpen size={15} />
                  <span>{a.choose}</span>
                </button>
                <Toggle checked={on} disabled={saving} label={label} onChange={(v) => setCat(cat, v)} />
              </div>
            );
          })}
        </div>
      </section>

      <div className="row wrap" style={{ gap: 12 }}>
        <button className="btn btn-primary" disabled={running || (!o.downloads && !o.desktop)} onClick={() => void runNow()}>
          {running ? <Spinner size={14} /> : <Sparkles size={15} />}
          <span>{running ? a.running : a.runNow}</span>
        </button>
        <span className="small faint">
          {lastRun ? fmt(a.last, { when: lastRun, n: st.lastMoved }) + " · " : ""}
          {fmt(a.total, { n: st.totalMoved })}
        </span>
      </div>
      <div className="small faint">
        {a.tray}{" "}
        <button className="link" onClick={() => navigate("settings")}>
          {a.openSettings}
        </button>
      </div>
    </>
  );
}
