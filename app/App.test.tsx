import { expect, open, test } from "nsh/test";
import { Session } from "stackchan-native";

function hopCode(error: unknown): string {
  if (error && typeof error === "object" && "code" in error) {
    const code = error.code;
    if (typeof code === "string") {
      return code;
    }
  }
  return "";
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

test("shows connect", async () => {
  const app = await open("./App.tsx");
  expect(app.texts()).toContain("Stack-chan");
  expect(app.texts()).toContain("down");
});
