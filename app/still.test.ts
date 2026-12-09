import { expect, test } from "nsh/test";
import { stillFileName } from "./still";

test("still file name is a local timestamp jpeg", () => {
  expect(stillFileName(new Date(2026, 11, 9, 15, 4, 5))).toBe(
    "stackchan-20261209-150405.jpg",
  );
});
