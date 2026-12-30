import {
  Check,
  Crop,
  ChevronLeft,
  ChevronRight,
  ImagePlus,
  FolderPlus,
  Pencil,
  Plus,
  RotateCcw,
  Shuffle,
  Trash2,
  X,
} from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { modalMotion, useModalKeys } from "../../components/Dialogs";
import {
  ErrorState,
  PageHeader,
  Skeleton,
  Spinner,
  Tabs,
  Toggle,
  notify,
  useCalm,
} from "../../components/ui";
import { CropEditor } from "./CropEditor";
import { fmt, useT } from "../../i18n";
import { ask } from "../../lib/store";
import { api, isTauri, on, pickImages, pickPath } from "../../lib/api";
import { useAsync } from "../../lib/hooks";
import type { WallAddResult, WallItem, WallOptions, WallState } from "../../lib/types";

const EXT = ["jpg", "jpeg", "jfif", "png", "bmp", "webp", "gif"];
const extOk = (p: string) =>
  EXT.includes(p.split(".").pop()?.toLowerCase() ?? "");

export function WallpapersPage() {
  const t = useT();
  const w = t.wallpapers;
  const st = useAsync(api.wallpaperState);
  const data = st.data;
  const [selection, setSelection] = useState<Set<string> | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [cropping, setCropping] = useState<WallItem | null>(null);
  const [view, setView] = useState<{ list: WallItem[]; index: number } | null>(
    null,
  );
  const [dragOver, setDragOver] = useState(false);
  const [mode, setMode] = useState<"picture" | "solid" | null>(null);
  const [choice, setChoice] = useState<string | null>(null);
  const color = choice ?? data?.color ?? "#161619";
  const reloadRef = useRef(st.reload);
  reloadRef.current = st.reload;

  // The tray rotation changed the wallpaper: refresh the "current" mark.
  useEffect(() => {
    let off: (() => void) | undefined;
    let dead = false;
    void on("wallpaper://changed", () => void reloadRef.current()).then((f) =>
      dead ? f() : (off = f),
    );
    return () => {
      dead = true;
      off?.();
    };
  }, []);

  const run = async (
    key: string,
    fn: () => Promise<WallState>,
    ok?: string,
  ) => {
    if (busy) return;
    setBusy(key);
    try {
      const updated = await fn();
      st.setData(updated);
      if (key !== "options" && key !== "add" && key !== "rename") {
        setMode(null);
        setChoice(null);
      }
      if (ok) notify.ok(ok);
    } catch (e) {
      notify.err(e);
      void st.reload();
    } finally {
      setBusy(null);
    }
  };

  useEffect(() => {
    const refresh = () => { if (!busy) void reloadRef.current(); };
    window.addEventListener("focus", refresh);
    navigator.mediaDevices?.addEventListener("devicechange", refresh);
    return () => {
      window.removeEventListener("focus", refresh);
      navigator.mediaDevices?.removeEventListener("devicechange", refresh);
    };
  }, [busy]);

  const setWall = (it: WallItem) =>
    run(it.id, () => api.wallpaperSet(it.id), w.setDone);

  const setOpt = (patch: Partial<WallOptions>) => {
    if (data) void run("options", () => api.wallpaperOptions({ ...data.options, ...patch }));
  };

  const add = async (fn: () => Promise<WallAddResult>) => {
    await run("add", async () => {
      const r = await fn();
      if (r.added) notify.ok(fmt(w.added, { n: r.added }));
      if (r.duplicates) notify.ok(fmt(w.duplicate, { n: r.duplicates }));
      if (r.failed.length) notify.err(fmt(w.addFailed, { list: r.failed.slice(0, 3).join(", ") }));
      return r.state;
    });
  };
  const pickFolder = async () => {
    const path = await pickPath({ directory: true }).catch((e) => { notify.err(e); return null; });
    if (path) await add(() => api.wallpaperFolder(path));
  };
  const addPaths = async (paths: string[]) => {
    const list = paths.filter(extOk);
    if (!list.length) return notify.err(w.notImage);
    await add(() => api.wallpaperAdd(list));
  };
  const remove = async (items: WallItem[]) => {
    if (!items.length || busy) return;
    const label = items.length > 1 ? t.common.delete + " (" + items.length + ")" : t.common.delete;
    if (await ask({
      title: w.remove, text: w.removeHint,
      details: items.map((item, i) => items.length > 1 ? (i + 1) + ". " + item.name : item.name),
      confirmLabel: label, cancelLabel: t.common.cancel, danger: true,
    })) {
      await run("remove", async () => {
        const updated = await api.wallpaperRemove(items.map((item) => item.id));
        setSelection(null);
        return updated;
      }, w.removed);
    }
  };
  const toggleItem = (id: string) => {
    const next = new Set(selection);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    setSelection(next);
  };
  const addRef = useRef(addPaths);
  addRef.current = addPaths;

  const pick = async () => {
    try {
      const paths = await pickImages(EXT);
      if (paths.length) void addPaths(paths);
    } catch (e) {
      notify.err(e);
    }
  };

  // Drop pictures from Explorer onto the window.
  useEffect(() => {
    if (!isTauri) return;
    let off: (() => void) | undefined;
    let dead = false;
    void import("@tauri-apps/api/webview")
      .then(({ getCurrentWebview }) =>
        getCurrentWebview().onDragDropEvent((e) => {
          const p = e.payload;
          if (p.type === "enter" || p.type === "over") setDragOver(true);
          else if (p.type === "leave") setDragOver(false);
          else if (p.type === "drop") {
            setDragOver(false);
            void addRef.current(p.paths);
          }
        }),
      )
      .then((f) => (dead ? f() : (off = f)));
    return () => {
      dead = true;
      off?.();
    };
  }, []);

  // Inline rename in "My wallpapers": Enter / leaving the field saves, Esc cancels.
  const [edit, setEditState] = useState<{ id: string; text: string } | null>(null);
  const editRef = useRef<{ id: string; text: string } | null>(null);
  const setEdit = (v: { id: string; text: string } | null) => {
    editRef.current = v;
    setEditState(v);
  };
  // Runs once per edit: Enter, Esc or leaving the field, whichever comes first.
  const finishEdit = async (save: boolean) => {
    const e = editRef.current;
    if (!e) return;
    setEdit(null);
    const name = e.text.trim();
    const old = data?.mine.find((x) => x.id === e.id)?.name;
    if (!save || !name || name === old) return;
    try {
      await run("rename", () => api.wallpaperRename(e.id, name));
    } catch (err) {
      notify.err(err);
    }
  };

  const card = (it: WallItem, list: WallItem[], i: number) => {
    const active = data?.current === it.id;
    const setting = busy === it.id;
    const picking = !it.builtin && selection !== null;
    const checked = selection?.has(it.id) ?? false;
    return (
      <div key={it.id} className={`wp-card${(picking ? checked : active) ? " active" : ""}`}>
        <button
          className="wp-thumb"
          disabled={!!busy}
          aria-pressed={picking ? checked : undefined}
          onClick={() => picking ? toggleItem(it.id) : setView({ list, index: i })}
          aria-label={`${picking ? w.select : w.view}: ${it.name}`}
        >
          <img
            src={it.thumb}
            alt=""
            loading="lazy"
            draggable={false}
          />
        </button>
        {edit?.id === it.id ? (
          <div className="wp-meta editing">
            <input
              className="wp-name-input"
              autoFocus
              maxLength={60}
              value={edit.text}
              aria-label={w.rename}
              onFocus={(e) => e.currentTarget.select()}
              onChange={(e) => setEdit({ id: it.id, text: e.target.value })}
              onKeyDown={(e) => {
                if (e.key === "Enter") void finishEdit(true);
                else if (e.key === "Escape") {
                  e.stopPropagation();
                  void finishEdit(false);
                }
              }}
              onBlur={() => void finishEdit(true)}
            />
          </div>
        ) : (
          <div className="wp-meta">
            <span className="wp-name">{it.name}</span>
            {active ? <span className="wp-badge">{w.active}</span> : null}
          </div>
        )}
        {!picking && !it.builtin && edit?.id !== it.id && (
          <button className={"wp-edit wp-crop" + (data?.crops[it.id.slice(2)] ? " saved" : "")}
            title={w.crop} aria-label={w.crop} disabled={!!busy || disconnected}
            onClick={() => setCropping(it)}>
            <Crop size={15} />
          </button>
        )}
        {!picking && !it.builtin && edit?.id !== it.id ? (
          <button
            className="wp-edit"
            title={w.rename}
            aria-label={w.rename}
            disabled={!!busy}
            onClick={() => setEdit({ id: it.id, text: it.name })}
          >
            <Pencil size={13} />
          </button>
        ) : null}
        {!picking && !it.builtin ? (
          <button
            className="wp-del"
            title={w.remove}
            aria-label={w.remove}
            disabled={!!busy}
            onClick={() => void remove([it])}
          >
            <Trash2 size={14} />
          </button>
        ) : null}
        {picking ? (
          <span className="wp-mark" aria-hidden="true">{checked && <Check size={17} />}</span>
        ) : (
          <button
            className={`wp-plus${active ? " on" : ""}`}
            title={active ? w.active : w.setNow}
            aria-label={active ? w.active : w.setNow}
            disabled={disconnected || (!!busy && !setting)}
            onClick={() => !active && setWall(it)}
          >
            {setting ? (
              <Spinner size={16} />
            ) : active ? (
              <Check size={18} strokeWidth={2.5} />
            ) : (
              <Plus size={18} strokeWidth={2.5} />
            )}
          </button>
        )}
      </div>
    );
  };

  const o = data?.options;
  const disconnected = !!o?.monitor && !data?.monitors.some((m) => m.id === o.monitor);
  const background = o?.monitor ? "picture" : mode ?? (data?.color ? "solid" : "picture");
  const mine = data?.mine ?? [];
  const builtin = data?.builtin ?? [];
  const selected = mine.filter((item) => selection?.has(item.id));
  const allSelected = selected.length === mine.length;

  return (
    <>
      <PageHeader
        title={w.title}
        sub={w.sub}
        right={
          <div style={{ display: "flex", gap: 8 }}>
            {data?.canRestore ? (
              <button
                className="btn btn-ghost"
                disabled={!!busy}
                onClick={() => run("restore", api.wallpaperRestore, w.restored)}
              >
                {busy === "restore" ? (
                  <Spinner size={16} />
                ) : (
                  <RotateCcw size={16} />
                )}
                {w.restore}
              </button>
            ) : null}
            <button
              className="btn btn-secondary"
              disabled={!!busy || !data || disconnected}
              onClick={() => run("next", api.wallpaperNext)}
            >
              {busy === "next" ? <Spinner size={16} /> : <Shuffle size={16} />}
              {w.next}
            </button>
          </div>
        }
      />

      {st.error && !data ? (
        <ErrorState error={st.error} onRetry={() => void st.reload()} />
      ) : (
        <>
          <section className="card wp-settings" aria-busy={!!busy}>
            {o && data ? (
              <>
                {(data.monitors.length > 1 || !!o.monitor) && (
                  <div className="wp-row">
                    <div className="cell-main">
                      <div className="wp-label">{w.monitor}</div>
                      <div className="wp-hint">{w.monitorHint}</div>
                    </div>
                    <select aria-label={w.monitor} className="select" value={o.monitor} disabled={!!busy}
                      onChange={(e) => {
                        const monitor = e.target.value;
                        setMode("picture");
                        setOpt({ monitor, fit: monitor && o.fit === "span" ? "fill" : o.fit });
                      }}>
                      <option value="">{w.allMonitors}</option>
                      {disconnected && <option disabled value={o.monitor}>{w.disconnected}</option>}
                      {data.monitors.map((m, i) => (
                        <option key={m.id} value={m.id}>
                          {w.monitor} {i + 1} · {m.width}×{m.height}{m.primary ? " (" + w.primary + ")" : ""}
                        </option>
                      ))}
                    </select>
                  </div>
                )}
                <div className="wp-row">
                  {o.monitor ? <span className="wp-label">{w.picture}</span> : <div inert={!!busy}>
                    <Tabs value={background} onChange={setMode}
                      items={[{ id: "picture", label: w.picture }, { id: "solid", label: w.solid }]} />
                  </div>}
                  {background === "picture" &&
                    <label className="row" style={{ gap: 12 }}>
                      {w.fit}
                      <select className="select" value={o.fit} disabled={!!busy}
                        onChange={(e) => setOpt({ fit: e.target.value as WallOptions["fit"] })}>
                        {Object.entries({ fill: w.fitFill, fit: w.fitFit, stretch: w.fitStretch, center: w.fitCenter, tile: w.fitTile, span: w.fitSpan })
                          .filter(([id]) => !o.monitor || id !== "span")
                          .map(([id, label]) => <option key={id} value={id}>{label}</option>)}
                      </select>
                    </label>}
                </div>
                {background === "solid" ? (
                  <div className="wp-row">
                    <div className="row wrap" style={{ gap: 8 }}>
                      {["#161619", "#393D46", "#637385", "#18466D", "#256357", "#704555", "#614E82", "#BC8E61"].map((c) =>
                        <button key={c} className="wp-swatch" aria-label={c} aria-pressed={color === c}
                          style={{ backgroundColor: c }} onClick={() => setChoice(c)} />)}
                      <input type="color" aria-label={w.solid} value={color}
                        onChange={(e) => setChoice(e.target.value.toUpperCase())} />
                      <span className="small">{color}</span>
                    </div>
                    <button className="btn btn-primary" disabled={!!busy || (data.color === color && !o.auto)}
                      onClick={() => run("color", () => api.wallpaperColor(color), w.setDone)}>
                      {busy === "color" ? <Spinner /> : <Check size={16} />}{w.applyColor}
                    </button>
                  </div>
                ) : (
                  <>
                    <div className="wp-row">
                      <div className="cell-main">
                        <div className="wp-label">{w.auto}</div>
                        <div className="wp-hint">{data.paused ? w.paused : w.autoHint}</div>
                      </div>
                      <Toggle checked={o.auto} disabled={!!busy} onChange={(auto) => setOpt({ auto })} label={w.auto} />
                    </div>
                    {o.auto && <div className="wp-auto-inner" inert={!!busy}>
                      <div className="wp-row">
                        <label className="row" style={{ gap: 12 }}>
                          {w.every}
                          <select className="select" value={o.interval} onChange={(e) => setOpt({ interval: Number(e.target.value) })}>
                            {[1, 5, 10, 15, 30, 60, 360, 1440, 0].map((n) =>
                              <option key={n} value={n}>{n === 0 ? w.iLogin : n === 1440 ? w.i1440 : n === 360 ? w.i360 : n === 60 ? w.i60 : w.i15.replace("15", String(n))}</option>)}
                          </select>
                        </label>
                        <Tabs value={o.source} onChange={(source) => setOpt({ source })}
                          items={[{ id: "all", label: w.srcAll }, { id: "mine", label: w.srcMine }, { id: "builtin", label: w.srcBuiltin }]} />
                      </div>
                      <div className="wp-row">
                        <div className="wp-label">{w.shuffle}</div>
                        <Toggle checked={o.shuffle} onChange={(shuffle) => setOpt({ shuffle })} label={w.shuffle} />
                      </div>
                      {(data.isLaptop || o.pauseOnBattery) && <div className="wp-row">
                        <div className="wp-label">{w.pauseBattery}</div>
                        <Toggle checked={o.pauseOnBattery} onChange={(pauseOnBattery) => setOpt({ pauseOnBattery })} label={w.pauseBattery} />
                      </div>}
                    </div>}
                  </>
                )}
                {data.rotationError && <div role="alert" className="notice warn">{data.rotationError}</div>}
              </>
            ) : <Skeleton h={86} />}
          </section>

          <div className="wp-head">
            <h2 className="section-title">
              {w.mine}
              {mine.length ? (
                <span className="wp-count">{mine.length}</span>
              ) : null}
            </h2>
            <div className="row" style={{ gap: 8, flexWrap: "wrap" }}>
              {selection && mine.length ? (
                <>
                  <button className="btn btn-secondary sm" disabled={!!busy} onClick={() => setSelection(null)}>
                    {t.common.cancel}
                  </button>
                  <button className="btn btn-secondary sm" disabled={!!busy}
                    onClick={() => setSelection(new Set(allSelected ? [] : mine.map((item) => item.id)))}>
                    {allSelected ? w.clearSelection : w.selectAll}
                  </button>
                  <button className="btn btn-danger sm" disabled={!!busy || !selected.length}
                    onClick={() => void remove(selected)}>
                    {busy === "remove" ? <Spinner size={14} /> : <Trash2 size={15} />}
                    {t.common.delete} ({selected.length})
                  </button>
                </>
              ) : (
                <>
                  {!!mine.length && (
                    <button className="btn btn-secondary sm" disabled={!!busy} onClick={() => setSelection(new Set())}>
                      {w.select}
                    </button>
                  )}
                  <button className="btn btn-secondary sm" title={w.folderHint} onClick={pickFolder} disabled={!!busy}>
                    <FolderPlus size={15} />{w.folder}
                  </button>
                  {!!mine.length && (
                    <button className="btn btn-secondary sm" onClick={pick} disabled={!!busy}>
                      {busy === "add" ? <Spinner size={14} /> : <Plus size={15} />}
                      {w.add}
                    </button>
                  )}
                </>
              )}
            </div>
          </div>
          {!data ? (
            <Skeleton h={150} r={16} />
          ) : mine.length === 0 ? (
            <button className="wp-empty" onClick={pick} disabled={!!busy}>
              {busy === "add" ? (
                <Spinner size={26} />
              ) : (
                <ImagePlus size={28} strokeWidth={1.5} />
              )}
              <span>{w.emptyMine}</span>
              <small>{w.formats}</small>
            </button>
          ) : (
            <div className="wp-grid">
              {mine.map((it, i) => card(it, mine, i))}
            </div>
          )}

          <div className="wp-head">
            <h2 className="section-title">{w.builtin}</h2>
          </div>
          <div className="wp-grid">
            {data
              ? builtin.map((it, i) => card(it, builtin, i))
              : Array.from({ length: 6 }, (_, i) => (
                  <Skeleton key={i} h={150} r={16} />
                ))}
          </div>
        </>
      )}

      {createPortal(
        <>
          <AnimatePresence>
            {cropping && data && (
              <CropEditor key={cropping.id} item={cropping} data={data} busy={!!busy}
                close={() => setCropping(null)}
                save={(crop) => run("crop", async () => {
                  const updated = await api.wallpaperCrop(cropping.id, crop, data.options.monitor);
                  setCropping(null);
                  return updated;
                }, w.setDone)} />
            )}
            {view && data ? (
              <Viewer
                key="viewer"
                list={view.list}
                index={view.index}
                current={data.current}
                busy={busy}
                onIndex={(index) => setView({ ...view, index })}
                onClose={() => setView(null)}
                onCrop={(item) => { setView(null); setCropping(item); }}
                onSet={(it) => void setWall(it)}
              />
            ) : null}
          </AnimatePresence>

          <AnimatePresence>
            {dragOver ? (
              <motion.div
                className="wp-drop"
                initial={{ opacity: 0 }}
                animate={{ opacity: 1 }}
                exit={{ opacity: 0 }}
                transition={{ duration: 0.15 }}
              >
                <div className="wp-drop-box">
                  <ImagePlus size={34} strokeWidth={1.5} />
                  <span>{w.drop}</span>
                </div>
              </motion.div>
            ) : null}
          </AnimatePresence>
        </>,
        document.body,
      )}
    </>
  );
}

function Viewer({
  list,
  index,
  current,
  busy,
  onIndex,
  onClose,
  onSet,
  onCrop,
}: {
  list: WallItem[];
  index: number;
  current: string | null;
  busy: string | null;
  onIndex: (i: number) => void;
  onClose: () => void;
  onCrop: (it: WallItem) => void;
  onSet: (it: WallItem) => void;
}) {
  const t = useT();
  const w = t.wallpapers;
  const calm = useCalm();
  const boxRef = useRef<HTMLDivElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const [loaded, setLoaded] = useState<string | null>(null);
  useModalKeys(true, boxRef, closeRef, onClose);

  const it = list[Math.min(index, list.length - 1)];
  const n = list.length;
  const go = (d: number) => onIndex((index + d + n) % n);

  // Full picture comes from the backend (the page cannot read local files); cached per id.
  const [full, setFull] = useState<Record<string, string>>({});
  const id = it?.id;
  useEffect(() => {
    if (!id || full[id]) return;
    let dead = false;
    api
      .wallpaperView(id)
      .then((src) => !dead && src && setFull({ [id]: src }))
      .catch(() => undefined);
    return () => {
      dead = true;
    };
  }, [id, full]);

  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if (n < 2) return;
      if (e.key === "ArrowLeft") onIndex((index - 1 + n) % n);
      else if (e.key === "ArrowRight") onIndex((index + 1) % n);
    };
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, [index, n, onIndex]);

  if (!it) return null;
  const active = current === it.id;
  const ar = it.width > 0 && it.height > 0 ? it.width / it.height : 16 / 9;
  const ready = loaded === it.id;

  return (
    <motion.div
      className="modal-backdrop"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      exit={{ opacity: 0 }}
      transition={{ duration: 0.2 }}
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <motion.div
        ref={boxRef}
        className="wp-viewer"
        role="dialog"
        aria-modal="true"
        aria-label={it.name}
        {...modalMotion(calm)}
      >
        <div
          className="wp-stage"
          style={{
            aspectRatio: String(ar),
            width: `min(1100px, 86vw, calc(72vh * ${ar.toFixed(4)}))`,
          }}
        >
          <img
            className={full[it.id] ? "wp-stage-img wp-stage-thumb" : "wp-stage-img"}
            src={it.thumb}
            alt=""
            draggable={false}
          />
          {full[it.id] ? (
            <img
              key={it.id}
              className="wp-stage-img"
              style={{ opacity: ready ? 1 : 0 }}
              src={full[it.id]}
              alt={it.name}
              draggable={false}
              onLoad={() => setLoaded(it.id)}
            />
          ) : null}
          {n > 1 ? (
            <>
              <button
                className="wp-nav left"
                onClick={() => go(-1)}
                aria-label={w.prev}
              >
                <ChevronLeft size={22} />
              </button>
              <button
                className="wp-nav right"
                onClick={() => go(1)}
                aria-label={w.nextOne}
              >
                <ChevronRight size={22} />
              </button>
            </>
          ) : null}
          <button
            ref={closeRef}
            className="wp-close"
            onClick={onClose}
            aria-label={t.common.close}
          >
            <X size={18} />
          </button>
        </div>
        <div className="wp-viewer-bar">
          <div className="cell-main">
            <div className="wp-viewer-name">{it.name}</div>
            {it.width > 0 ? (
              <div className="wp-hint">
                {it.width} × {it.height}
              </div>
            ) : null}
          </div>
          {!it.builtin && (
            <button className="btn btn-secondary" disabled={!!busy} onClick={() => onCrop(it)}>
              <Crop size={16} />{w.crop}
            </button>
          )}
          <button
            className="btn btn-primary"
            disabled={active || !!busy}
            onClick={() => onSet(it)}
          >
            {busy === it.id ? (
              <Spinner size={16} />
            ) : active ? (
              <Check size={16} />
            ) : (
              <Plus size={16} />
            )}
            {active ? w.active : w.setNow}
          </button>
        </div>
      </motion.div>
    </motion.div>
  );
}
