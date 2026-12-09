import {
  Scroll,
  Storage,
  Text,
  View,
  cleanup,
  effect,
  mount,
  signal,
  windowSize,
  type Signal,
} from "nsh";
import { Button, Input, Popover, Slider } from "nsh/base";
import { Window } from "nsh/desktop";
import { LiveJpeg, PcmIo, Session, Still, StillJpeg, type Health } from "stackchan-native";
import { stillFileName } from "./still";

const session = new Session();
const HOST_KEY = "stackchan.host";
const DEFAULT_HOST = "stackchan.local";
const SPIN_VEL = 400;
const WIDE_MIN = 860;
const FLASH_MS = 1500;

type Tab = "pose" | "light" | "info";
type Tone = "primary" | "ghost" | "quiet";

const RGB_PRESETS: [number, number, number][] = [
  [255, 255, 255],
  [255, 148, 36],
  [255, 48, 64],
  [64, 220, 128],
  [64, 128, 255],
  [0, 0, 0],
];

const TONE: Record<Tone, string> = {
  primary: "bg-primary text-primary-foreground border-transparent",
  ghost: "bg-card text-foreground border-border",
  quiet: "bg-transparent text-muted-foreground border-transparent",
};

function hopCode(error: unknown): string {
  if (error && typeof error === "object" && "code" in error) {
    const code = error.code;
    if (typeof code === "string" && code.length > 0) {
      return code;
    }
  }
  return "device";
}

function numeric(value: number | [number, number]): number {
  return typeof value === "number" ? value : value[0];
}

function hex(r: number, g: number, b: number): string {
  const part = (n: number) =>
    Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, "0");
  return `#${part(r)}${part(g)}${part(b)}`;
}

function uptime(ms: number): string {
  const minutes = Math.floor(ms / 60000);
  if (minutes < 60) {
    return `${minutes} min`;
  }
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

function signalPercent(rssi: number | null | undefined): string {
  if (rssi == null) {
    return "—";
  }
  return `${rssi} dBm · ${Math.max(0, Math.min(100, 2 * (rssi + 100)))}%`;
}

function ActionButton(props: {
  label: string;
  onPress: () => void;
  tone?: Tone;
  disabled?: boolean;
  busy?: boolean;
  class?: string;
}) {
  return (
    <Button
      class={`flex-row items-center justify-center gap-2 rounded-xl border px-4 py-2.5 ${TONE[props.tone ?? "ghost"]} ${props.class ?? ""}`}
      disabled={props.disabled}
      busy={props.busy}
      activeStyle={{ opacity: 0.75 }}
      onPress={props.onPress}
    >
      <Text class="text-sm font-medium">{props.label}</Text>
    </Button>
  );
}

function HoldButton(props: {
  label: string;
  onDown: () => void;
  onUp: () => void;
  pressed: boolean;
  class?: string;
}) {
  return (
    <Button
      class={`flex-row items-center justify-center rounded-xl border px-4 py-3 ${
        props.pressed
          ? "bg-primary text-primary-foreground border-transparent"
          : "bg-card text-foreground border-border"
      } ${props.class ?? ""}`}
      activeStyle={{ opacity: 0.75 }}
      onPressDown={props.onDown}
      onPressUp={props.onUp}
    >
      <Text class="text-sm font-semibold">{props.label}</Text>
    </Button>
  );
}

function FieldSlider(props: {
  label: string;
  value: number;
  min: number;
  max: number;
  unit: string;
  accent: string;
  onChange: (value: number) => void;
}) {
  return (
    <View class="gap-1.5">
      <View class="flex-row items-baseline justify-between">
        <Text class="text-sm font-medium text-foreground">{props.label}</Text>
        <Text class="text-xs tabular-nums text-muted-foreground">
          {props.value}
          {props.unit}
        </Text>
      </View>
      <Slider
        value={props.value}
        min={props.min}
        max={props.max}
        step={1}
        class="h-7"
        trackClass="h-7 justify-center"
        indicatorClass="h-1.5 rounded-full bg-muted"
        rangeClass={`rounded-full ${props.accent}`}
        thumbClass="size-4 rounded-full border-2 border-background bg-foreground"
        onChange={(event) => props.onChange(numeric(event.value))}
      />
      <View class="flex-row justify-between">
        <Text class="text-[11px] text-muted-foreground">
          {props.min}
          {props.unit}
        </Text>
        <Text class="text-[11px] text-muted-foreground">
          {props.max}
          {props.unit}
        </Text>
      </View>
    </View>
  );
}

function Stat(props: { label: string; value: string }) {
  return (
    <View class="flex-row items-center justify-between gap-4 border-b border-border py-2.5">
      <Text class="text-xs text-muted-foreground">{props.label}</Text>
      <Text class="text-xs font-medium tabular-nums text-foreground">{props.value}</Text>
    </View>
  );
}

function Swatch(props: { color: string; onPress: () => void }) {
  return (
    <Button
      class="size-9 items-center justify-center rounded-full border border-border"
      accessibilityLabel={props.color}
      style={{ backgroundColor: props.color }}
      onPress={props.onPress}
    />
  );
}

function SectionLabel(props: { children: string }) {
  return (
    <Text class="text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
      {props.children}
    </Text>
  );
}

function PosePanel(props: {
  yaw: Signal<number>;
  pitch: Signal<number>;
  spinYaw: Signal<number>;
  spinPitch: Signal<number>;
  onLook: () => void;
  onHome: () => void;
  onStop: () => void;
  onYawDown: (dir: number) => void;
  onYawUp: () => void;
  onPitchDown: (dir: number) => void;
  onPitchUp: () => void;
}) {
  return (
    <View class="gap-5">
      <View class="gap-4">
        <FieldSlider
          label="Yaw"
          value={props.yaw()}
          min={-128}
          max={128}
          unit="°"
          accent="bg-sky-500"
          onChange={(value) => props.yaw.set(value)}
        />
        <FieldSlider
          label="Pitch"
          value={props.pitch()}
          min={5}
          max={85}
          unit="°"
          accent="bg-sky-500"
          onChange={(value) => props.pitch.set(value)}
        />
      </View>
      <View class="flex-row gap-2">
        <ActionButton label="Look" tone="primary" class="flex-1" onPress={props.onLook} />
        <ActionButton label="Home" class="flex-1" onPress={props.onHome} />
        <ActionButton label="Stop" tone="quiet" onPress={props.onStop} />
      </View>
      <View class="gap-2">
        <SectionLabel>Drive</SectionLabel>
        <View class="items-center gap-2">
          <HoldButton
            label="▲  Pitch +"
            pressed={props.spinPitch() > 0}
            class="w-40"
            onDown={() => props.onPitchDown(1)}
            onUp={props.onPitchUp}
          />
          <View class="flex-row gap-2">
            <HoldButton
              label="◀  Yaw −"
              pressed={props.spinYaw() < 0}
              class="w-36"
              onDown={() => props.onYawDown(-1)}
              onUp={props.onYawUp}
            />
            <HoldButton
              label="Yaw +  ▶"
              pressed={props.spinYaw() > 0}
              class="w-36"
              onDown={() => props.onYawDown(1)}
              onUp={props.onYawUp}
            />
          </View>
          <HoldButton
            label="▼  Pitch −"
            pressed={props.spinPitch() < 0}
            class="w-40"
            onDown={() => props.onPitchDown(-1)}
            onUp={props.onPitchUp}
          />
        </View>
        <Text class="text-[11px] text-muted-foreground">
          Hold to drive. Diagonals combine both axes. Releasing an axis stops that axis.
        </Text>
      </View>
    </View>
  );
}

function LightPanel(props: {
  red: Signal<number>;
  green: Signal<number>;
  blue: Signal<number>;
  onApply: () => void;
  onPreset: (color: [number, number, number]) => void;
}) {
  const current = () => hex(props.red(), props.green(), props.blue());
  return (
    <View class="gap-5">
      <View class="flex-row items-center gap-3 rounded-2xl border border-border bg-card p-3">
        <View class="size-12 rounded-full border border-border" style={{ backgroundColor: current() }} />
        <View class="flex-1 gap-0.5">
          <Text class="text-sm font-semibold text-foreground">Face light</Text>
          <Text class="text-xs tabular-nums text-muted-foreground">{current()}</Text>
        </View>
        <ActionButton label="Apply" tone="primary" onPress={props.onApply} />
      </View>
      <View class="gap-4">
        <FieldSlider
          label="Red"
          value={props.red()}
          min={0}
          max={255}
          unit=""
          accent="bg-red-500"
          onChange={(value) => props.red.set(value)}
        />
        <FieldSlider
          label="Green"
          value={props.green()}
          min={0}
          max={255}
          unit=""
          accent="bg-emerald-500"
          onChange={(value) => props.green.set(value)}
        />
        <FieldSlider
          label="Blue"
          value={props.blue()}
          min={0}
          max={255}
          unit=""
          accent="bg-blue-500"
          onChange={(value) => props.blue.set(value)}
        />
      </View>
      <View class="gap-2">
        <SectionLabel>Presets</SectionLabel>
        <View class="flex-row gap-2">
          {RGB_PRESETS.map((color) => (
            <Swatch
              color={hex(color[0], color[1], color[2])}
              onPress={() => props.onPreset(color)}
            />
          ))}
        </View>
      </View>
    </View>
  );
}

function InfoPanel(props: {
  health: Signal<Health | null>;
  host: Signal<string>;
  linked: () => boolean;
  connecting: () => boolean;
  target: () => string;
}) {
  const h = () => props.health();
  return (
    <View class="gap-1">
      <Stat
        label="Connection"
        value={props.linked() ? "linked" : props.connecting() ? "connecting" : "offline"}
      />
      <Stat label="Host" value={h()?.wifi.ip ?? (props.target() || props.host())} />
      <Stat label="Wi-Fi" value={h()?.wifi.ssid ?? "—"} />
      <Stat label="Signal" value={signalPercent(h()?.wifi.rssi)} />
      <Stat label="Battery" value={h()?.battery_mv != null ? `${h()?.battery_mv} mV` : "—"} />
      <Stat
        label="Pose"
        value={
          h()?.pose
            ? `${h()?.pose?.yaw_deg}° / ${h()?.pose?.pitch_deg}°${h()?.pose?.spinning ? " · spinning" : ""}`
            : "—"
        }
      />
      <Stat label="Camera" value={h()?.camera ?? "—"} />
      <Stat
        label="Audio"
        value={
          h()
            ? `${h()?.audio.uplink ? "uplink" : "silent"}${h()?.audio.ptt ? " · ptt" : ""}`
            : "—"
        }
      />
      <Stat
        label="UDP"
        value={h() ? `${h()?.udp_rx} rx · ${h()?.udp_drops} drop` : "—"}
      />
      <Stat label="Uptime" value={h() ? uptime(h()!.uptime_ms) : "—"} />
      <Text class="pt-3 text-[11px] text-muted-foreground">
        One hop peer per device. Another client's hello kicks this session.
      </Text>
    </View>
  );
}

function App() {
  const host = signal(DEFAULT_HOST);
  const health = signal<Health | null>(null);
  const error = signal("");
  const muted = signal(false);
  const connecting = signal(false);
  const tab = signal<Tab>("pose");
  const yaw = signal(0);
  const pitch = signal(45);
  const red = signal(0);
  const green = signal(255);
  const blue = signal(0);
  const pttOn = signal(false);
  const spinYaw = signal(0);
  const spinPitch = signal(0);
  const stillOpen = signal(false);
  const capturing = signal(false);
  const copying = signal(false);
  const saving = signal(false);
  const copyDone = signal(false);
  const saveDone = signal(false);
  let copyTimer = 0;
  let saveTimer = 0;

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
    Math.min((windowSize().width - 24) * 0.75, windowSize().height * 0.46);

  session.onHealth((h) => health.set(h));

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
    Still.clear();
    session.disconnect();
  });

  function fail(e: unknown) {
    error.set(hopCode(e));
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
    error.set("");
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
    error.set("");
    spinYaw.set(0);
    spinPitch.set(0);
    pttOn.set(false);
    session.disconnect();
    health.set(null);
  }

  async function lookNow() {
    spinYaw.set(0);
    spinPitch.set(0);
    error.set("");
    try {
      await session.look(yaw(), pitch());
    } catch (e) {
      fail(e);
    }
  }

  async function home() {
    spinYaw.set(0);
    spinPitch.set(0);
    error.set("");
    try {
      await session.home();
    } catch (e) {
      fail(e);
    }
  }

  async function stop() {
    spinYaw.set(0);
    spinPitch.set(0);
    error.set("");
    try {
      await session.stop();
    } catch (e) {
      fail(e);
    }
  }

  async function drive(nextYaw: number, nextPitch: number) {
    spinYaw.set(nextYaw);
    spinPitch.set(nextPitch);
    error.set("");
    if (nextYaw === 0 && nextPitch === 0) {
      try {
        await session.stop();
      } catch (e) {
        fail(e);
      }
      return;
    }
    try {
      await session.spin(nextYaw * SPIN_VEL, nextPitch * SPIN_VEL);
    } catch (e) {
      spinYaw.set(0);
      spinPitch.set(0);
      fail(e);
    }
  }

  async function sendRgb(r: number, g: number, b: number) {
    error.set("");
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
    error.set("");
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
    error.set("");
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
    error.set("");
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
    error.set("");
    try {
      await session.ptt(on);
    } catch (e) {
      pttOn.set(false);
      fail(e);
    }
  }

  function onYawDown(dir: number) {
    void drive(dir, spinPitch());
  }
  function onYawUp() {
    void drive(0, spinPitch());
  }
  function onPitchDown(dir: number) {
    void drive(spinYaw(), dir);
  }
  function onPitchUp() {
    void drive(spinYaw(), 0);
  }

  const settings = (
    <Popover
      placement="bottom"
      align="end"
      trigger={
        <Button
          class="size-9 items-center justify-center rounded-full border border-border bg-card"
          accessibilityLabel="Settings"
          activeStyle={{ opacity: 0.7 }}
        >
          <Text class="text-base text-foreground">⚙</Text>
        </Button>
      }
      popupClass="rounded-2xl border border-border bg-popover p-4 shadow-xl"
      popupStyle={{ width: 300 }}
    >
      <View class="gap-3">
        <View class="gap-1">
          <Text class="text-sm font-semibold text-foreground">Device</Text>
          <Text class="text-xs text-muted-foreground">
            Direct hop. Stop stackchan-host serve before connecting.
          </Text>
        </View>
        <Input
          class="rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground"
          value={host()}
          placeholder={DEFAULT_HOST}
          onChange={(event) => host.set(String(event.value))}
          onKeyDown={(event) => {
            if (event.key === "Enter") {
              void connect();
            }
          }}
        />
        <View class="flex-row gap-2">
          <ActionButton
            label={connecting() ? "Connecting…" : "Connect"}
            tone="primary"
            disabled={connecting()}
            busy={connecting()}
            class="flex-1"
            onPress={() => void connect()}
          />
          <ActionButton
            label="Disconnect"
            disabled={!linked() && !connecting()}
            class="flex-1"
            onPress={disconnect}
          />
        </View>
        <View class="flex-row items-center gap-2">
          <View class={`size-2 rounded-full ${dot()}`} />
          <Text class="text-xs text-muted-foreground">
            {linked() ? `Linked to ${target()}` : state()}
          </Text>
        </View>
      </View>
    </Popover>
  );

  const stage = (
    <View
      testID="preview-stage"
      class="relative min-h-0 overflow-hidden bg-black"
      style={wide() ? { flex: 1 } : { height: previewHeight() }}
    >
      <View style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}>
        <LiveJpeg class="w-full h-full" style={{ backgroundColor: "#000000" }} />
      </View>

      {!linked() && !connecting() ? (
        <View
          class="items-center justify-center gap-3 px-8"
          style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}
        >
          <View class="rounded-full bg-black/45 px-3 py-1.5">
            <Text class="text-sm text-white/80">No camera feed</Text>
          </View>
          <ActionButton label="Connect" tone="primary" onPress={() => void connect()} />
        </View>
      ) : null}

      {connecting() ? (
        <View
          class="items-center justify-center"
          style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}
        >
          <View class="rounded-full bg-black/45 px-3 py-1.5">
            <Text class="text-sm text-white/80">Connecting…</Text>
          </View>
        </View>
      ) : null}

      <View
        class="flex-row items-center gap-1.5 rounded-full border border-white/10 bg-black/45 px-2.5 py-1"
        style={{ position: "absolute", top: 12, left: 12 }}
      >
        <View class={`size-1.5 rounded-full ${dot()}`} />
        <Text class="text-[11px] font-medium text-white/90">{state()}</Text>
      </View>

      {pttOn() ? (
        <View
          class="flex-row items-center gap-1.5 rounded-full bg-destructive px-2.5 py-1"
          style={{ position: "absolute", top: 12, right: 12 }}
        >
          <Text class="text-[11px] font-semibold text-white">Talking</Text>
        </View>
      ) : null}

      {capturing() && !stillOpen() ? (
        <View
          class="items-center justify-center"
          style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}
        >
          <View class="rounded-full bg-black/45 px-3 py-1.5">
            <Text class="text-sm text-white/80">Capturing…</Text>
          </View>
        </View>
      ) : null}

      {stillOpen() ? (
        <View
          class="bg-black"
          style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}
        >
          <StillJpeg class="w-full h-full" />
          <View
            class="rounded-full border border-white/10 bg-black/45 px-2.5 py-1"
            style={{ position: "absolute", top: 12, right: 12 }}
          >
            <Text class="text-[11px] font-medium text-white/90">Still</Text>
          </View>
        </View>
      ) : null}
    </View>
  );

  const preview = (
    <View
      testID="preview"
      class="min-w-0 min-h-0 overflow-hidden rounded-2xl border border-border bg-card"
      style={wide() ? { flex: 1 } : undefined}
    >
      {stage}
      <View testID="preview-actions" class="gap-2 border-t border-border p-2.5">
        {stillOpen() ? (
          <View class="flex-row items-center gap-2">
            <ActionButton
              label={copying() ? "Copying…" : copyDone() ? "Copied" : "Copy"}
              busy={copying()}
              disabled={copying() || saving()}
              class="flex-1"
              onPress={() => void copyStill()}
            />
            <ActionButton
              label={saving() ? "Saving…" : saveDone() ? "Saved" : "Save"}
              tone="primary"
              busy={saving()}
              disabled={copying() || saving()}
              class="flex-1"
              onPress={() => void saveStill()}
            />
            <ActionButton label="Close" class="flex-1" onPress={clearStill} />
          </View>
        ) : (
          <View class="flex-row items-center gap-2">
            <ActionButton
              label={muted() ? "Unmute" : "Mute"}
              tone="ghost"
              onPress={() => muted.set(!muted())}
            />
            <ActionButton
              label={capturing() ? "Capturing…" : "Snapshot"}
              tone="primary"
              busy={capturing()}
              class="flex-1"
              onPress={() => void snapshot()}
            />
            <Button
              class="flex-1 flex-row items-center justify-center rounded-xl bg-destructive px-4 py-2.5"
              activeStyle={{ opacity: 0.75 }}
              onPressDown={() => void ptt(true)}
              onPressUp={() => void ptt(false)}
            >
              <Text class="text-sm font-semibold text-white">
                {pttOn() ? "Release to stop" : "Hold to talk"}
              </Text>
            </Button>
          </View>
        )}
      </View>
    </View>
  );

  const tabs: { value: Tab; label: string }[] = [
    { value: "pose", label: "Pose" },
    { value: "light", label: "Light" },
    { value: "info", label: "Info" },
  ];

  const controls = (
    <View class="flex-1 min-h-0">
      <View class="p-4 pb-2">
        <View class="flex-row rounded-xl bg-muted p-1">
          {tabs.map((entry) => (
            <Button
              class={`flex-1 items-center justify-center rounded-lg py-2 ${
                tab() === entry.value ? "bg-background shadow-sm" : ""
              }`}
              selected={tab() === entry.value}
              activeStyle={{ opacity: 0.8 }}
              onPress={() => tab.set(entry.value)}
            >
              <Text
                class={`text-xs font-semibold ${
                  tab() === entry.value ? "text-foreground" : "text-muted-foreground"
                }`}
              >
                {entry.label}
              </Text>
            </Button>
          ))}
        </View>
      </View>
      <Scroll class="flex-1 min-h-0" contentClass="gap-4 p-4 pt-2 pb-6">
        {tab() === "pose" ? (
          <PosePanel
            yaw={yaw}
            pitch={pitch}
            spinYaw={spinYaw}
            spinPitch={spinPitch}
            onLook={() => void lookNow()}
            onHome={() => void home()}
            onStop={() => void stop()}
            onYawDown={onYawDown}
            onYawUp={onYawUp}
            onPitchDown={onPitchDown}
            onPitchUp={onPitchUp}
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

      <View class="flex-row items-center gap-3 border-b border-border px-4 py-3">
        <View class="size-9 items-center justify-center rounded-xl bg-primary">
          <Text class="text-base font-bold text-primary-foreground">S</Text>
        </View>
        <View class="flex-1 gap-0.5">
          <Text class="text-base font-semibold text-foreground">Stack-chan</Text>
          <View class="flex-row items-center gap-1.5">
            <View class={`size-1.5 rounded-full ${dot()}`} />
            <Text class="text-xs text-muted-foreground" style={{ numberOfLines: 1 }}>
              {subtitle()}
            </Text>
          </View>
        </View>
        {settings}
      </View>

      {error() ? (
        <View class="flex-row items-center gap-2 border-b border-border bg-destructive/10 px-4 py-2">
          <Text class="flex-1 text-xs font-medium text-destructive">{error()}</Text>
          <Button
            class="rounded-full px-2 py-1"
            activeStyle={{ opacity: 0.6 }}
            onPress={() => error.set("")}
          >
            <Text class="text-xs text-muted-foreground">Dismiss</Text>
          </Button>
        </View>
      ) : null}

      <View
        class="flex-1 min-h-0"
        style={{
          flexDirection: wide() ? "row" : "column",
          gap: wide() ? 0 : 12,
          padding: wide() ? 0 : 12,
        }}
      >
        <View
          class="min-h-0 min-w-0"
          style={{
            flexGrow: wide() ? 1 : 0,
            flexShrink: wide() ? 1 : 0,
            padding: wide() ? 12 : 0,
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
