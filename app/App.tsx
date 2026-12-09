import {
  Scroll,
  Storage,
  View,
  cleanup,
  effect,
  mount,
  signal,
  windowSize,
} from "nsh";
import { ToastManager } from "nsh/base";
import { Window } from "nsh/desktop";
import { PcmIo, Still, type Health } from "stackchan-native";
import { Header } from "./chrome/Header";
import { TabBar } from "./chrome/TabBar";
import { Toasts } from "./chrome/Toasts";
import {
  DRIVE_INTERVAL,
  DEFAULT_HOST,
  FLASH_MS,
  HOST_KEY,
  PITCH_MAX,
  PITCH_MIN,
  STICK_DEAD,
  TOAST_POLL,
  TOAST_TIMEOUT,
  WIDE_MIN,
  YAW_MAX,
  type Tab,
} from "./constants";
import { hopCode, pitchToNy, signalPercent } from "./format";
import { InfoPanel } from "./panels/InfoPanel";
import { LightPanel } from "./panels/LightPanel";
import { PosePanel } from "./panels/PosePanel";
import { PreviewActions } from "./preview/PreviewActions";
import { PreviewStage } from "./preview/PreviewStage";
import { session } from "./session";
import { stillFileName } from "./still";

function App() {
  const host = signal(DEFAULT_HOST);
  const health = signal<Health | null>(null);
  const toasts = new ToastManager();
  const toastTick = signal(0);
  const muted = signal(false);
  const connecting = signal(false);
  const tab = signal<Tab>("pose");
  const yaw = signal(0);
  const pitch = signal(45);
  const red = signal(0);
  const green = signal(255);
  const blue = signal(0);
  const pttOn = signal(false);
  const knobX = signal(0);
  const knobY = signal(0);
  const stickHeld = signal(false);
  const stickW = signal(0);
  const stickH = signal(0);
  const stickLast = { at: 0 };
  let pitchSynced = false;
  const stillOpen = signal(false);
  const capturing = signal(false);
  const copying = signal(false);
  const saving = signal(false);
  const copyDone = signal(false);
  const saveDone = signal(false);
  let copyTimer = 0;
  let saveTimer = 0;
  let toastTimer = 0;
  let toastExpanded = false;

  const wide = () => windowSize().width >= WIDE_MIN;
  const linked = () => health() !== null;
  const target = () => session.target;
  const state = () => (linked() ? "Online" : connecting() ? "Connecting" : "Offline");
  const dot = () =>
    linked() ? "bg-emerald-500" : connecting() ? "bg-amber-500" : "bg-muted-foreground";
  const ip = () => health()?.wifi.ip ?? target();
  const subtitle = () =>
    linked()
      ? `${ip() || "hop"} · ${signalPercent(health()?.wifi.rssi)}`
      : connecting()
        ? `Dialing ${host()}…`
        : "Not connected";
  const previewHeight = () =>
    Math.min(windowSize().width * 0.75, windowSize().height * 0.46);

  session.onHealth((h) => {
    health.set(h);
    if (!h) {
      // Next connection gets its own one-time joystick sync.
      pitchSynced = false;
      return;
    }
    if (pitchSynced || !h.pose) {
      return;
    }
    pitchSynced = true;
    if (stickHeld()) {
      return;
    }
    // The stick mirrors the device pitch once; the form keeps its own value.
    const current = Math.max(PITCH_MIN, Math.min(PITCH_MAX, Math.round(h.pose.pitch_deg)));
    knobY.set(pitchToNy(current));
  });

  effect(() => {
    void Storage.getItem(HOST_KEY).then((saved) => {
      if (saved && saved.trim()) {
        host.set(saved.trim());
      }
    });
  });

  cleanup(() => {
    clearTimeout(copyTimer);
    clearTimeout(saveTimer);
    clearTimeout(toastTimer);
    toasts.dispose();
    Still.clear();
    session.disconnect();
  });

  function pumpToasts() {
    clearTimeout(toastTimer);
    toastTimer = 0;
    toastTick.update((n) => n + 1);
    if (toasts.isEmpty()) {
      return;
    }
    toastTimer = setTimeout(() => {
      toasts.advance(toastExpanded);
      pumpToasts();
    }, TOAST_POLL);
  }

  function visibleToasts() {
    toastTick();
    return toasts.visible(3);
  }

  function dismissToast(id: string) {
    if (toasts.dismiss(id)) {
      pumpToasts();
    }
  }

  function fail(e: unknown) {
    const code = hopCode(e);
    if (toasts.get("error") === code) {
      return;
    }
    toasts.push("error", code, { timeout: TOAST_TIMEOUT });
    pumpToasts();
  }

  function resetStick() {
    stickHeld.set(false);
    knobX.set(0);
    knobY.set(0);
  }

  function stickSend(yaw: number, deg: number) {
    void session.drive(yaw, deg).catch(fail);
  }

  function stickApply(x: number, y: number, force: boolean) {
    const width = stickW();
    const height = stickH();
    if (width <= 0 || height <= 0) {
      return;
    }
    const nx = Math.max(-1, Math.min(1, (x / width) * 2 - 1));
    const ny = Math.max(-1, Math.min(1, (y / height) * 2 - 1));
    knobX.set(nx);
    knobY.set(ny);
    // Horizontal is a velocity with a dead zone; vertical is the absolute pitch.
    const next = Math.round(PITCH_MAX + ((ny + 1) / 2) * (PITCH_MIN - PITCH_MAX));
    const yawVel = Math.abs(nx) < STICK_DEAD ? 0 : Math.round(-nx * YAW_MAX);
    const now = Date.now();
    if (!force && now - stickLast.at < DRIVE_INTERVAL) {
      return;
    }
    stickLast.at = now;
    stickSend(yawVel, next);
  }

  function stickDown(x: number, y: number) {
    stickHeld.set(true);
    stickApply(x, y, true);
  }

  function stickMove(x: number, y: number) {
    if (!stickHeld()) {
      return;
    }
    stickApply(x, y, false);
  }

  function stickUp() {
    if (!stickHeld()) {
      return;
    }
    // Release stops yaw at once and keeps the pitch target, bypassing the throttle.
    const ny = knobY();
    stickHeld.set(false);
    knobX.set(0);
    stickSend(0, Math.round(PITCH_MAX + ((ny + 1) / 2) * (PITCH_MIN - PITCH_MAX)));
  }

  function clearStill() {
    clearTimeout(copyTimer);
    clearTimeout(saveTimer);
    copyTimer = 0;
    saveTimer = 0;
    Still.clear();
    stillOpen.set(false);
    copying.set(false);
    saving.set(false);
    copyDone.set(false);
    saveDone.set(false);
  }

  async function connect() {
    connecting.set(true);
    try {
      const next = host().trim() || DEFAULT_HOST;
      host.set(next);
      await Storage.setItem(HOST_KEY, next);
      await session.connect(next);
    } catch (e) {
      fail(e);
    } finally {
      connecting.set(false);
    }
  }

  function disconnect() {
    resetStick();
    pttOn.set(false);
    session.disconnect();
    health.set(null);
  }

  async function lookNow() {
    resetStick();
    try {
      await session.look(yaw(), pitch());
    } catch (e) {
      fail(e);
    }
  }

  async function home() {
    resetStick();
    try {
      await session.home();
    } catch (e) {
      fail(e);
    }
  }

  async function stop() {
    resetStick();
    try {
      await session.stop();
    } catch (e) {
      fail(e);
    }
  }

  async function sendRgb(r: number, g: number, b: number) {
    try {
      await session.rgb(r, g, b);
    } catch (e) {
      fail(e);
    }
  }

  function applyRgb() {
    void sendRgb(red(), green(), blue());
  }

  function pickPreset(color: [number, number, number]) {
    red.set(color[0]);
    green.set(color[1]);
    blue.set(color[2]);
    void sendRgb(color[0], color[1], color[2]);
  }

  async function snapshot() {
    capturing.set(true);
    try {
      await session.still();
      stillOpen.set(true);
    } catch (e) {
      fail(e);
    } finally {
      capturing.set(false);
    }
  }

  async function copyStill() {
    if (!stillOpen()) {
      return;
    }
    copying.set(true);
    copyDone.set(false);
    try {
      await Still.copy();
      copyDone.set(true);
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => copyDone.set(false), FLASH_MS);
    } catch (e) {
      fail(e);
    } finally {
      copying.set(false);
    }
  }

  async function saveStill() {
    if (!stillOpen()) {
      return;
    }
    saving.set(true);
    saveDone.set(false);
    try {
      const saved = await Still.save(stillFileName());
      if (saved) {
        saveDone.set(true);
        clearTimeout(saveTimer);
        saveTimer = setTimeout(() => saveDone.set(false), FLASH_MS);
      }
    } catch (e) {
      fail(e);
    } finally {
      saving.set(false);
    }
  }

  async function ptt(on: boolean) {
    pttOn.set(on);
    try {
      await session.ptt(on);
    } catch (e) {
      pttOn.set(false);
      fail(e);
    }
  }

  const preview = (
    <View
      testID="preview"
      class="min-w-0 min-h-0 overflow-hidden"
      style={wide() ? { flex: 1 } : undefined}
    >
      <PreviewStage
        linked={linked}
        connecting={connecting}
        state={state}
        dot={dot}
        pttOn={pttOn}
        capturing={capturing}
        stillOpen={stillOpen}
        wide={wide}
        height={previewHeight}
        onConnect={() => void connect()}
      />
      <PreviewActions
        stillOpen={stillOpen}
        capturing={capturing}
        copying={copying}
        copyDone={copyDone}
        saving={saving}
        saveDone={saveDone}
        muted={muted}
        pttOn={pttOn}
        onSnapshot={() => void snapshot()}
        onCopy={() => void copyStill()}
        onSave={() => void saveStill()}
        onClose={clearStill}
        onToggleMute={() => muted.set(!muted())}
        onPtt={(on) => void ptt(on)}
      />
    </View>
  );

  const controls = (
    <View class="flex-1 min-h-0">
      <TabBar tab={tab} />
      <Scroll class="flex-1 min-h-0" contentClass="gap-4 p-4 pt-2 pb-6">
        {tab() === "pose" ? (
          <PosePanel
            yaw={yaw}
            pitch={pitch}
            knobX={knobX}
            knobY={knobY}
            onLook={() => void lookNow()}
            onHome={() => void home()}
            onStop={() => void stop()}
            onStickSize={(width, height) => {
              stickW.set(width);
              stickH.set(height);
            }}
            onStickDown={stickDown}
            onStickMove={stickMove}
            onStickUp={stickUp}
          />
        ) : tab() === "light" ? (
          <LightPanel
            red={red}
            green={green}
            blue={blue}
            onApply={applyRgb}
            onPreset={pickPreset}
          />
        ) : (
          <InfoPanel
            health={health}
            host={host}
            linked={linked}
            connecting={connecting}
            target={target}
          />
        )}
      </Scroll>
    </View>
  );

  return (
    <View class="flex-1 min-h-0 bg-background pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]">
      <PcmIo muted={muted()} />

      <Toasts
        entries={visibleToasts}
        onDismiss={dismissToast}
        onCancel={() => {
          toasts.dismissAll();
          pumpToasts();
        }}
        onExpandedChange={(expanded) => {
          toastExpanded = expanded;
        }}
      />

      <Header
        dot={dot}
        subtitle={subtitle}
        host={host}
        linked={linked}
        connecting={connecting}
        target={target}
        state={state}
        onConnect={() => void connect()}
        onDisconnect={disconnect}
      />

      <View
        class="flex-1 min-h-0"
        style={{
          flexDirection: wide() ? "row" : "column",
        }}
      >
        <View
          class="min-h-0 min-w-0"
          style={{
            flexGrow: wide() ? 1 : 0,
            flexShrink: wide() ? 1 : 0,
          }}
        >
          {preview}
        </View>
        <View
          testID="controls"
          class="border-border"
          style={{
            width: wide() ? 380 : undefined,
            flexGrow: wide() ? 0 : 1,
            flexShrink: 1,
            minHeight: 0,
            borderLeftWidth: wide() ? 1 : 0,
            borderTopWidth: wide() ? 0 : 1,
          }}
        >
          {controls}
        </View>
      </View>
    </View>
  );
}

mount(() => (
  <Window id="main" title="Stack-chan">
    {App}
  </Window>
));
