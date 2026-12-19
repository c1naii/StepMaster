import { describe, expect, it } from "vitest";
import { dicts, fmt, LANGS } from "./index";
import { SORT_CATS } from "../lib/types";

describe.each(LANGS)("Personalization in $id", ({ id }) => {
  const { disk, wallpapers } = dicts[id];

  it("labels every sorting category and delay, including the safety window", () => {
    for (const cat of SORT_CATS) expect(disk.cat[cat].trim()).not.toBe("");
    expect(disk.autosort.delays).toHaveLength(4);
    expect(disk.autosort.delays[0]).toMatch(/2.*3/);
    expect(fmt(disk.autosort.offline, { list: "Test" })).toContain("Test");
  });

  it("distinguishes wallpaper positions and displays skipped duplicates", () => {
    const w = wallpapers;
    expect(new Set([w.fitFill, w.fitFit, w.fitCenter, w.fitSpan, w.fitTile, w.fitStretch]).size).toBe(6);
    expect(fmt(w.duplicate, { n: 17 })).toContain("17");
  });
});
