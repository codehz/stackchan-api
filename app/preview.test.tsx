import { expect, open, test } from "nsh/test";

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
