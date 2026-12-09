import { expect, open, test } from "nsh/test";

function has(texts: string[], needle: string): boolean {
  return texts.some((text) => text.includes(needle));
}

test("shows controls on a narrow screen", async () => {
  const app = await open("./App.tsx", { width: 390, height: 844 });
  const texts = app.texts();
  expect(texts).toContain("Stack-chan");
  expect(texts).toContain("Offline");
  expect(texts).toContain("Pose");
  expect(texts).toContain("Light");
  expect(texts).toContain("Info");
  expect(texts).toContain("Look");
  expect(has(texts, "Drag left/right")).toBe(true);
  expect(app.layout("id:stick")).not.toBeNull();
  expect(texts).toContain("Snapshot");
  expect(texts).toContain("Hold to talk");
});

test("shows controls on a wide screen", async () => {
  const app = await open("./App.tsx", { width: 1280, height: 800 });
  const texts = app.texts();
  expect(texts).toContain("Stack-chan");
  expect(texts).toContain("Pose");
  expect(texts).toContain("Snapshot");
  expect(texts).toContain("Hold to talk");
});

test("error toast floats without shifting layout", async () => {
  const app = await open("./App.tsx", { width: 390, height: 844 });
  const previewBefore = app.layout("id:preview");
  const controlsBefore = app.layout("id:controls");
  await app.press("Look");
  expect(app.texts()).toContain("device");
  const previewAfter = app.layout("id:preview");
  const controlsAfter = app.layout("id:controls");
  expect(previewBefore).not.toBeNull();
  expect(controlsBefore).not.toBeNull();
  expect(previewAfter).not.toBeNull();
  expect(controlsAfter).not.toBeNull();
  expect(Math.abs(previewAfter!.y - previewBefore!.y)).toBeLessThan(0.5);
  expect(Math.abs(previewAfter!.height - previewBefore!.height)).toBeLessThan(0.5);
  expect(Math.abs(controlsAfter!.y - controlsBefore!.y)).toBeLessThan(0.5);
  expect(Math.abs(controlsAfter!.height - controlsBefore!.height)).toBeLessThan(0.5);
});

test("narrow layout keeps controls below the preview", async () => {
  const app = await open("./App.tsx", { width: 390, height: 844 });
  const preview = app.layout("id:preview");
  const controls = app.layout("id:controls");
  expect(preview).not.toBeNull();
  expect(controls).not.toBeNull();
  expect(preview!.y + preview!.height).toBeLessThanOrEqual(controls!.y);
});

test("wide layout keeps controls beside the preview", async () => {
  const app = await open("./App.tsx", { width: 1280, height: 800 });
  const preview = app.layout("id:preview");
  const controls = app.layout("id:controls");
  expect(preview).not.toBeNull();
  expect(controls).not.toBeNull();
  expect(preview!.x + preview!.width).toBeLessThanOrEqual(controls!.x);
});

test("preview actions sit below the picture", async () => {
  for (const size of [
    { width: 390, height: 844 },
    { width: 1280, height: 800 },
  ]) {
    const app = await open("./App.tsx", size);
    const stage = app.layout("id:preview-stage");
    const actions = app.layout("id:preview-actions");
    expect(stage).not.toBeNull();
    expect(actions).not.toBeNull();
    expect(stage!.y + stage!.height).toBeLessThanOrEqual(actions!.y);
    expect(actions!.x).toBeGreaterThanOrEqual(stage!.x);
    expect(actions!.x + actions!.width).toBeLessThanOrEqual(stage!.x + stage!.width + 1);
  }
});
