// "Auto-sort": while the app runs, new files in Downloads (and the Desktop, if asked) move into
// folders by type. Rules per type: sort or leave, default folder or the user's own one.
import { useAction, useAsync } from "../../lib/hooks";
import { Check, History, SlidersHorizontal, ChevronDown, FolderOpen, Globe, Plus, RotateCcw, Sparkles, X } from "lucide-react";
import { useEffect, useState } from "react";
import { ErrorState, SkeletonRows, Spinner, Tabs, Toggle, notify } from "../../components/ui";
import { fmt, useLang, useT } from "../../i18n";
import { localeOf } from "../../lib/format";
import { api, pickPath, subscribe } from "../../lib/api";
import { useStore } from "../../lib/store";
import { SORT_CATS, type AutoSortOptions, type SiteSeen, type SortCat, type SourceRule } from "../../lib/types";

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
  const [cat, setCategory] = useState<SortCat>("pictures");
  const [expanded, setExpanded] = useState(false);
  const [showSources, setShowSources] = useState(false);
  const [sites, setSites] = useState<SiteSeen[] | null>(null);
  const { busy, run } = useAction();
  const state = useAsync(api.autosortGet);
  useEffect(() => subscribe("autosort://changed", () => void state.reload()), [state.reload]);
  useEffect(() => {
    if (showSources && !sites) api.autosortSites().then(setSites, () => setSites([]));
  }, [showSources, sites]);

  const st = state.data;
  if (state.error) return <ErrorState error={state.error} onRetry={() => void state.reload()} />;
  if (!st) return <SkeletonRows rows={3} />;
  const o = st.options;
  const saving = !!busy;
  const save = (patch: Partial<AutoSortOptions>) => run("save", async () => {
    try {
      const updated = await api.autosortSet({ ...o, ...patch });
      state.setData(updated);
      return updated;
    } catch (e) {
      notify.err(e);
    }
  });
  const runNow = () => run("run", async () => {
    try {
      const updated = await api.autosortRun();
      state.setData(updated);
      notify.ok(updated.lastMoved ? fmt(a.moved, { n: updated.lastMoved }) : a.nothing);
    } catch (e) {
      notify.err(e);
      await state.reload();
    }
  });
  const chooseDir = async () => {
    const dir = await pickPath({ directory: true }).catch((e) => { notify.err(e); return null; });
    if (dir) await save({ dirs: { ...o.dirs, [cat]: dir } });
  };
  const resetDir = () => {
    const dirs = { ...o.dirs };
    delete dirs[cat];
    void save({ dirs });
  };
  const setRules = async (rules: SourceRule[]) => {
    const s = await save({ sources: { ...o.sources, [cat]: rules } });
    if (s && (s.options.sources[cat]?.length ?? 0) < rules.length) notify.err(a.badSite);
  };
  const on = !o.off.includes(cat);
  const dir = o.dirs[cat] ?? (o.windowsFolders ? st.winDirs[cat] : undefined);
  const noSource = !o.downloads && !o.desktop;
  const offline = st.unavailableDirs.map((c) => t.disk.cat[c]).join(", ");
  const last = st.lastRun && new Date(st.lastRun * 1000).toLocaleString(localeOf(lang), { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });

  return (
    <>
      <section className="card flush sort-main">
        <div className="setting-row">
          <div className="setting-text">
            <div className="setting-title">{a.title}</div>
            <div className="setting-desc">{a.desc}</div>
          </div>
          <Toggle label={a.title} checked={o.enabled} disabled={saving || (noSource && !o.enabled)} onChange={(enabled) => void save({ enabled })} />
        </div>
        <div className="setting-row">
          <div className="setting-title">{a.where}</div>
          <div className="row wrap" style={{ gap: 8 }}>
            {(["downloads", "desktop"] as const).map((id) => (
              <button key={id} className="btn btn-secondary sm sort-source" aria-pressed={o[id]} title={id === "desktop" ? st.desktopPath : st.downloadsPath}
                disabled={saving} onClick={() => {
                  const value = !o[id];
                  const other = id === "desktop" ? o.downloads : o.desktop;
                  void save({ [id]: value, enabled: o.enabled && (other || value) });
                }}>
                {o[id] ? <Check size={15} /> : <Plus size={15} />}{a[id]}
              </button>
            ))}
          </div>
        </div>
        <div className="setting-row">
          <div className="setting-text">
            <div className="setting-title">{a.winFolders}</div>
            <div className="setting-desc">{a.winFoldersDesc}</div>
          </div>
          <Toggle label={a.winFolders} checked={o.windowsFolders} disabled={saving} onChange={(windowsFolders) => void save({ windowsFolders })} />
        </div>
        <div className="setting-row">
          <div className="setting-text">
            {last ? <div className="setting-desc">{fmt(a.last, { when: last, n: st.lastMoved })}</div> : null}
            <button className="link" onClick={() => navigate("journal")}><History size={14} /> {t.nav.journal}</button>
          </div>
          <button className="btn btn-primary" disabled={saving || noSource} onClick={() => void runNow()}>
            {busy === "run" ? <Spinner size={15} /> : <Sparkles size={16} />}
            {busy === "run" ? a.running : a.runNow}
          </button>
        </div>
      </section>
      {noSource && <div className="notice">{a.selectFolder}</div>}
      {offline && <div className="notice warn">{fmt(a.offline, { list: offline })}</div>}
      {st.lastError && <div className="notice warn" role="alert">{st.lastError}</div>}
      <section className="card flush">
        <button className="sort-expand" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
          <SlidersHorizontal size={16} /> {a.advanced} <ChevronDown size={16} />
        </button>
        {expanded && <div className="sort-options">
          <div className="setting-row">
            <div className="setting-title">{a.delay}</div>
            <div inert={saving}><Tabs value={String(o.delay)} onChange={(v) => void save({ delay: Number(v) })}
              items={DELAYS.map((id, i) => ({ id, label: a.delays[i] }))} /></div>
          </div>
          <div className="setting-row">
            <div className="setting-text"><div className="setting-title">{a.rename}</div><div className="setting-desc">{a.renameDesc}</div></div>
            <Toggle checked={o.rename} disabled={saving} label={a.rename} onChange={(rename) => void save({ rename })} />
          </div>
          <div className="setting-row">
            <select className="select" aria-label={a.rules} value={cat} onChange={(e) => setCategory(e.target.value as SortCat)}>
              {SORT_CATS.map((c) => <option key={c} value={c}>{t.disk.cat[c]}</option>)}
            </select>
            <div className="cell-main"><div className="cell-sub truncate" title={dir}>{!on ? a.left : dir || fmt(a.defaultDir, { name: t.disk.cat[cat] })}</div></div>
            <Toggle checked={on} label={t.disk.cat[cat]} disabled={saving} onChange={(v) => void save({ off: v ? o.off.filter((c) => c !== cat) : [...o.off, cat] })} />
          </div>
          {on && <div className="setting-row">
            <button className="btn btn-ghost sm" aria-expanded={showSources} onClick={() => setShowSources(!showSources)}><Globe size={15} />{a.sources}<ChevronDown size={14} /></button>
            <div className="row" style={{ gap: 8 }}>
              {o.dirs[cat] && <button className="icon-btn" title={a.reset} aria-label={a.reset} disabled={saving} onClick={resetDir}><RotateCcw size={15} /></button>}
              <button className="btn btn-secondary sm" disabled={saving} onClick={() => void chooseDir()}><FolderOpen size={15} />{a.choose}</button>
            </div>
          </div>}
          {on && showSources && <Sources key={cat} rules={o.sources[cat] ?? []} bySite={o.bySite.includes(cat)} sites={sites} saving={saving}
            onRules={(rules) => void setRules(rules)} onBySite={(v) => void save({ bySite: v ? [...o.bySite, cat] : o.bySite.filter((c) => c !== cat) })} />}
        </div>}
      </section>
      {o.enabled && <div className="small faint">{a.tray} <button className="link" onClick={() => navigate("settings")}>{a.openSettings}</button></div>}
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
