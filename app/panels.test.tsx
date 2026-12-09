import { expect, open, test } from "nsh/test";

function has(texts: string[], needle: string): boolean {
  return texts.some((text) => text.includes(needle));
}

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
