import { expect, open, test } from "nsh/test";
import { Session } from "stackchan-native";
import { stillFileName } from "./still";

function hopCode(error: unknown): string {
  if (error && typeof error === "object" && "code" in error) {
    const code = error.code;
    if (typeof code === "string") {
      return code;
    }
  }
  return "";
}

function has(texts: string[], needle: string): boolean {
  return texts.some((text) => text.includes(needle));
}

test("look without connect is device", async () => {
  const session = new Session();
  let code = "";
  try {
    await session.look(0, 45);
  } catch (e) {
    code = hopCode(e);
  }
  expect(code).toBe("device");
  session.disconnect();
});

test("still without connect is device", async () => {
  const session = new Session();
  let code = "";
  try {
    await session.still();
  } catch (e) {
    code = hopCode(e);
  }
  expect(code).toBe("device");
  session.disconnect();
});

test("ptt without connect is device", async () => {
  const session = new Session();
  let code = "";
  try {
    await session.ptt(true);
  } catch (e) {
    code = hopCode(e);
  }
  expect(code).toBe("device");
  session.disconnect();
});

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

test("tabs switch panels", async () => {
  const app = await open("./App.tsx", { width: 390, height: 844 });
  await app.press("Info");
  expect(has(app.texts(), "Connection")).toBe(true);
  await app.press("Light");
  expect(has(app.texts(), "Face light")).toBe(true);
  await app.press("Pose");
  expect(has(app.texts(), "Drag left/right")).toBe(true);
});

test("look control without connect shows device", async () => {
  const app = await open("./App.tsx");
  await app.press("Look");
  expect(app.texts()).toContain("device");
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

test("joystick drag without connect shows device", async () => {
  const app = await open("./App.tsx", { width: 390, height: 844 });
  const stick = app.layout("id:stick");
  const knob = app.layout("id:stick-knob");
  await app.drag("id:stick", { x: 60, y: -40 });
  expect(app.texts()).toContain("device");
  const moved = app.layout("id:stick-knob");
  const stickAfter = app.layout("id:stick");
  expect(stick).not.toBeNull();
  expect(knob).not.toBeNull();
  expect(stickAfter).not.toBeNull();
  expect(moved).not.toBeNull();
  // Dragging up moves the knob above the stick's middle while the toast
  // floats over the layout, so compare offsets inside the stick.
  expect(moved!.y - stickAfter!.y).toBeLessThan(knob!.y - stick!.y);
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

test("live bar has snapshot, not save or copy", async () => {
  const app = await open("./App.tsx", { width: 390, height: 844 });
  const texts = app.texts();
  expect(texts).toContain("Snapshot");
  expect(texts).not.toContain("Copy");
  expect(texts).not.toContain("Save");
  expect(texts).not.toContain("Close");
});

test("failed snapshot stays on the live bar", async () => {
  const app = await open("./App.tsx");
  await app.press("Snapshot");
  const texts = app.texts();
  expect(texts).toContain("device");
  expect(texts).toContain("Snapshot");
  expect(texts).not.toContain("Copy");
  expect(texts).not.toContain("Save");
});

test("still file name is a local timestamp jpeg", () => {
  expect(stillFileName(new Date(2026, 11, 9, 15, 4, 5))).toBe(
    "stackchan-20261209-150405.jpg",
  );
});
