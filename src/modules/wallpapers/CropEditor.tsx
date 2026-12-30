import { useEffect, useRef, useState } from "react";
import { Check, Minus, Plus, RotateCcw } from "lucide-react";
import { useModalKeys } from "../../components/Dialogs";
import { Spinner } from "../../components/ui";
import { useT } from "../../i18n";
import { api } from "../../lib/api";
import type { WallCrop, WallItem, WallState } from "../../lib/types";

const initial = { zoom: 1, x: 0.5, y: 0.5 };
const clamp = (v: number) => Math.max(0, Math.min(1, v));

export function CropEditor({ item, data, busy, close, save }: {
  item: WallItem;
  data: WallState;
  busy: boolean;
  close: () => void;
  save: (crop: WallCrop | null) => void;
}) {
  const t = useT();
  const w = t.wallpapers;
  const box = useRef<HTMLDivElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; y: number; crop: WallCrop } | null>(null);
  const [src, setSrc] = useState(item.thumb);
  const [crop, setCrop] = useState<WallCrop | null>(data.crops[item.id.slice(2)] ?? initial);
  const [preview, setPreview] = useState(data.options.monitor);
  const { monitor, fit } = data.options;
  const screens = data.monitors;
  const span = fit === "span" && screens.length > 1;
  const screen = screens.find((m) => m.id === preview) ?? screens[0] ?? window.screen;
  const width = span ? Math.max(...screens.map((m) => m.left + m.width)) - Math.min(...screens.map((m) => m.left)) : screen.width;
  const height = span ? Math.max(...screens.map((m) => m.top + m.height)) - Math.min(...screens.map((m) => m.top)) : screen.height;
  const value = crop ?? initial;
  const scale = Math.max(width / item.width, height / item.height) * value.zoom;
  const rw = (item.width * scale) / width;
  const rh = (item.height * scale) / height;
  const zoom = (percent: number) => setCrop({ ...value, zoom: Math.max(25, Math.min(500, percent)) / 100 });
  const percent = Math.round(value.zoom * 100);
  const cancel = () => { if (!busy) close(); };
  useModalKeys(true, box, stage, cancel);

  useEffect(() => {
    let dead = false;
    api.wallpaperView(item.id).then((url) => {
      if (!dead && url) setSrc(url);
    }).catch(() => undefined);
    return () => { dead = true; };
  }, [item.id]);

  const move = (origin: WallCrop, dx: number, dy: number) => {
    const axis = (start: number, delta: number, ratio: number) =>
      Math.abs(1 - ratio) < 0.0001 ? start : clamp(start + delta / (1 - ratio));
    setCrop({ ...origin, x: axis(origin.x, dx, rw), y: axis(origin.y, dy, rh) });
  };

  return (
    <div className="modal-backdrop" onMouseDown={(e) => e.target === e.currentTarget && cancel()}>
      <div className="wp-crop-box" ref={box} role="dialog" aria-modal="true" aria-label={w.crop}>
        <div className="wp-row">
          <div className="cell-main">
            <div className="wp-viewer-name">{w.crop} · {item.name}</div>
            <div className="wp-hint">{crop ? w.cropHint : w.cropDefault}</div>
          </div>
          {!monitor && !span && screens.length > 1 ? (
            <label className="row" style={{ gap: 8 }}>
              {w.cropPreview}
              <select tabIndex={0} className="select" value={preview || screens[0].id}
                onChange={(e) => setPreview(e.target.value)} disabled={busy}>
                {screens.map((m, i) => <option key={m.id} value={m.id}>
                  {w.monitor} {i + 1} · {m.width}×{m.height}
                </option>)}
              </select>
            </label>
          ) : <span className="wp-hint">{width} × {height}</span>}
        </div>
        <div ref={stage} className="wp-crop-stage" tabIndex={0} aria-label={w.cropHint}
          style={{ aspectRatio: String(width / height), width: "min(100%, calc(54vh * " + width / height + "))" }}
          onPointerDown={(e) => {
            if (busy || e.button !== 0) return;
            e.currentTarget.setPointerCapture(e.pointerId);
            drag.current = { x: e.clientX, y: e.clientY, crop: value };
          }}
          onLostPointerCapture={() => { drag.current = null; }}
          onPointerMove={(e) => {
            if (busy || !drag.current || !e.currentTarget.hasPointerCapture(e.pointerId)) return;
            const start = drag.current;
            move(start.crop, (e.clientX - start.x) / e.currentTarget.clientWidth,
              (e.clientY - start.y) / e.currentTarget.clientHeight);
          }}
          onWheel={(e) => { if (!busy) zoom(percent - Math.sign(e.deltaY) * 5); }}
          onKeyDown={(e) => {
            if (busy || !["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(e.key)) return;
            e.preventDefault();
            move(value, e.key === "ArrowLeft" ? -0.02 : e.key === "ArrowRight" ? 0.02 : 0,
              e.key === "ArrowUp" ? -0.02 : e.key === "ArrowDown" ? 0.02 : 0);
          }}>
          {!crop && (fit === "tile" || fit === "center") ? (
            <div style={{
              position: "absolute", inset: 0, backgroundImage: "url(" + JSON.stringify(src) + ")",
              backgroundSize: item.width / width * 100 + "% " + item.height / height * 100 + "%",
              backgroundPosition: fit === "tile" ? "top left" : "center",
              backgroundRepeat: fit === "tile" ? "repeat" : "no-repeat",
            }} />
          ) : <img draggable={false} src={src} alt={item.name}
            style={crop ? {
              width: rw * 100 + "%", height: rh * 100 + "%",
              left: (1 - rw) * crop.x * 100 + "%", top: (1 - rh) * crop.y * 100 + "%",
            } : { width: "100%", height: "100%", objectFit: fit === "stretch" ? "fill" : fit === "fit" ? "contain" : "cover" }} />}
        </div>
        <div className="wp-crop-controls">
          <div className="row" style={{ gap: 10 }}>
            <button className="btn btn-ghost sm" aria-label="−" disabled={busy || percent <= 25} onClick={() => zoom(percent - 5)}><Minus size={16} /></button>
            <input type="range" tabIndex={0} min={25} max={500} value={percent} aria-label={w.zoom}
              disabled={busy} onChange={(e) => zoom(Number(e.target.value))} />
            <button className="btn btn-ghost sm" aria-label="+" disabled={busy || percent >= 500} onClick={() => zoom(percent + 5)}><Plus size={16} /></button>
            <output>{percent}%</output>
          </div>
          <button className="btn btn-ghost sm" disabled={busy || !crop} onClick={() => setCrop(null)}>
            <RotateCcw size={15} />{w.cropReset}
          </button>
        </div>
        <div className="wp-row">
          <span className="wp-hint">{monitor ? w.monitor + " " + (screens.findIndex((m) => m.id === monitor) + 1) : w.allMonitors}</span>
          <div className="row" style={{ gap: 8 }}>
            <button className="btn btn-secondary" disabled={busy} onClick={cancel}>{t.common.cancel}</button>
            <button className="btn btn-primary" disabled={busy || (!!monitor && !screens.some((m) => m.id === monitor))}
              onClick={() => save(crop)}>
              {busy ? <Spinner /> : <Check size={16} />}{w.cropSave}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
