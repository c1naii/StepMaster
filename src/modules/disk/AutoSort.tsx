// "Auto-sort": while the app runs, new files in Downloads (and the Desktop, if asked) move into
// folders by type. Rules per type: sort or leave, default folder or the user's own one.
import { ChevronDown, FolderOpen, Globe, Plus, RotateCcw, Sparkles, X } from "lucide-react";
import { useEffect, useState } from "react";
import { ErrorState, SkeletonRows, Spinner, Tabs, Toggle, notify } from "../../components/ui";
import { fmt, useLang, useT } from "../../i18n";
import { localeOf } from "../../lib/format";
import { api, errorText, pickPath, subscribe } from "../../lib/api";
import { useStore } from "../../lib/store";
import { SORT_CATS, type AutoSortOptions, type AutoSortState, type SiteSeen, type SortCat, type SourceRule } from "../../lib/types";

const DELAYS = ["0", "60", "1440", "10080"] as const;

/** One-click sites; the ones the user really downloads from come first (api.autosortSites). */
const PRESETS: SiteSeen[] = [
  { site: "pinterest.com", name: "Pinterest", count: 0 },
  { site: "google.com", name: "Google", count: 0 },
  { site: "telegram", name: "Telegram", count: 0 },
  { site: "youtube.com", name: "YouTube", count: 0 },
  { site: "vk.com", name: "VK", count: 0 },
  { site: "discord.com", name: "Discord", count: 0 },
  { site: "instagram.com", name: "Instagram", count: 0 },
  { site: "x.com", name: "X", count: 0 },
];

export function AutoSort() {
  const t = useT();
  const lang = useLang();
  const a = t.disk.autosort;
  const navigate = useStore((s) => s.navigate);
  const [st, setSt] = useState<AutoSortState | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [running, setRunning] = useState(false);
  const [openCat, setOpenCat] = useState<SortCat | null>(null);
  const [sites, setSites] = useState<SiteSeen[] | null>(null);
  const toggleSources = (cat: SortCat) => {
    setOpenCat((c) => (c === cat ? null : cat));
    if (!sites) api.autosortSites().then(setSites, () => setSites([]));
  };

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

  const save = async (patch: Partial<AutoSortOptions>): Promise<AutoSortState | null> => {
    setSaving(true);
    try {
      const s = await api.autosortSet({ ...o, ...patch });
      setSt(s);
      return s;
    } catch (e) {
      notify.err(e);
      return null;
    } finally {
      setSaving(false);
    }
  };
  const setRules = async (cat: SortCat, rules: SourceRule[]) => {
    const s = await save({ sources: { ...o.sources, [cat]: rules } });
    // The backend drops what isn't a site: say so instead of silently losing the input.
    if (s && (s.options.sources[cat]?.length ?? 0) < rules.length) notify.err(a.badSite);
  };
  const setBySite = (cat: SortCat, v: boolean) => void save({ bySite: v ? [...o.bySite, cat] : o.bySite.filter((c) => c !== cat) });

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
            <div className="setting-title">{a.winFolders}</div>
            <div className="setting-desc">{a.winFoldersDesc}</div>
          </div>
          <Toggle checked={o.windowsFolders} disabled={saving} label={a.winFolders} onChange={(v) => void save({ windowsFolders: v })} />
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
            const dir = o.dirs[cat] ?? (o.windowsFolders ? st.winDirs[cat] : undefined);
            const label = t.disk.cat[cat];
            const rules = o.sources[cat] ?? [];
            // Rules count; "auto" when only "folder per site" is on.
            const badge = rules.length > 0 ? String(rules.length) : o.bySite.includes(cat) ? a.autoBadge : null;
            const open = openCat === cat;
            return (
              <div key={cat}>
              <div className="list-row">
                <div className="cell-main">
                  <div className="cell-title">{label}</div>
                  <div className="cell-sub truncate" title={dir}>
                    {!on ? a.left : dir ? dir : fmt(a.defaultDir, { name: label })}
                  </div>
                </div>
                {o.dirs[cat] ? (
                  <button className="icon-btn" aria-label={a.reset} title={a.reset} disabled={saving} onClick={() => resetDir(cat)}>
                    <RotateCcw size={15} />
                  </button>
                ) : null}
                <button className="btn btn-ghost sm" disabled={!on} aria-expanded={open} onClick={() => toggleSources(cat)}>
                  <Globe size={15} />
                  <span>{a.sources}</span>
                  {badge ? <span className="badge">{badge}</span> : null}
                  <ChevronDown size={14} style={{ transform: open ? "rotate(180deg)" : undefined, transition: "transform 160ms" }} />
                </button>
                <button className="btn btn-ghost sm" disabled={saving || !on} onClick={() => void chooseDir(cat)}>
                  <FolderOpen size={15} />
                  <span>{a.choose}</span>
                </button>
                <Toggle checked={on} disabled={saving} label={label} onChange={(v) => setCat(cat, v)} />
              </div>
              {open && on ? (
                <Sources
                  rules={rules}
                  bySite={o.bySite.includes(cat)}
                  sites={sites}
                  saving={saving}
                  onRules={(r) => void setRules(cat, r)}
                  onBySite={(v) => setBySite(cat, v)}
                />
              ) : null}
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

/** "Where it was downloaded from" rules of one type: site -> sub-folder. */
function Sources({
  rules,
  bySite,
  sites,
  saving,
  onRules,
  onBySite,
}: {
  rules: SourceRule[];
  bySite: boolean;
  sites: SiteSeen[] | null;
  saving: boolean;
  onRules: (r: SourceRule[]) => void;
  onBySite: (v: boolean) => void;
}) {
  const a = useT().disk.autosort;
  const [input, setInput] = useState("");
  const known = [...(sites ?? []), ...PRESETS.filter((p) => !sites?.some((s) => s.site === p.site))];
  const nameOf = (site: string) => known.find((k) => k.site === site)?.name ?? site;
  const suggest = known.filter((k) => !rules.some((r) => r.site === k.site)).slice(0, 12);
  const add = (site: string) => {
    if (!site.trim()) return;
    onRules([...rules, { site: site.trim(), folder: "" }]);
    setInput("");
  };
  const rename = (i: number, folder: string) => {
    if (folder.trim() === rules[i].folder) return;
    onRules(rules.map((r, j) => (j === i ? { ...r, folder } : r)));
  };

  return (
    <div className="src-panel">
      <div className="row" style={{ gap: 12 }}>
        <div className="cell-main">
          <div className="cell-title">{a.bySite}</div>
          <div className="cell-sub">{a.bySiteDesc}</div>
        </div>
        <Toggle checked={bySite} disabled={saving} label={a.bySite} onChange={onBySite} />
      </div>

      {rules.length > 0 ? (
        <div className="src-rules">
          {rules.map((r, i) => (
            <div key={`${r.site}|${r.folder}`} className="src-rule">
              <span className="truncate" title={r.site} style={{ minWidth: 0 }}>{nameOf(r.site)}</span>
              <span className="faint">→</span>
              <input
                className="input"
                style={{ height: 32, flex: 1, minWidth: 0 }}
                defaultValue={r.folder}
                aria-label={a.folderName}
                disabled={saving}
                onBlur={(e) => rename(i, e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && (e.target as HTMLInputElement).blur()}
              />
              <button className="icon-btn" aria-label={a.remove} title={a.remove} disabled={saving} onClick={() => onRules(rules.filter((_, j) => j !== i))}>
                <X size={15} />
              </button>
            </div>
          ))}
        </div>
      ) : (
        <div className="small faint">{a.noRules}</div>
      )}

      <form
        className="row"
        style={{ gap: 8 }}
        onSubmit={(e) => {
          e.preventDefault();
          add(input);
        }}
      >
        <input className="input" style={{ height: 34, flex: 1 }} value={input} placeholder={a.sitePlaceholder} aria-label={a.sitePlaceholder} onChange={(e) => setInput(e.target.value)} />
        <button className="btn btn-secondary sm" type="submit" disabled={saving || !input.trim()}>
          <Plus size={15} />
          <span>{a.add}</span>
        </button>
      </form>

      {suggest.length > 0 ? (
        <div className="row wrap" style={{ gap: 6 }}>
          <span className="small faint">{sites?.length ? a.seen : a.quick}</span>
          {suggest.map((k) => (
            <button key={k.site} className="chip chip-btn" disabled={saving} title={k.site} onClick={() => add(k.site)}>
              <Plus size={13} />
              <span className="truncate" style={{ maxWidth: 180 }}>{k.name}</span>
              {k.count > 0 ? <span className="faint">{k.count}</span> : null}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}
