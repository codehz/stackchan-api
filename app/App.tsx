import {
  Image,
  Scroll,
  Storage,
  Text,
  View,
  cleanup,
  effect,
  mount,
  signal,
  windowSize,
} from "nsh";
import { Input, Slider } from "nsh/base";
import { Window } from "nsh/desktop";
import { Badge, LiveJpeg, PcmIo, Session, type Health } from "stackchan-native";

const session = new Session();
const HOST_KEY = "stackchan.host";
const DEFAULT_HOST = "stackchan.local";
const SPIN_VEL = 400;

function hopCode(error: unknown): string {
  if (error && typeof error === "object" && "code" in error) {
    const code = error.code;
    if (typeof code === "string" && code.length > 0) {
      return code;
    }
  }
  return "device";
}

function formatHealth(h: Health | null): string {
  if (!h) {
    return "down";
  }
  const ip = h.wifi.ip ?? "—";
  const rssi = h.wifi.rssi ?? "—";
  const yaw = h.pose?.yaw_deg ?? "—";
  const pitch = h.pose?.pitch_deg ?? "—";
  const mv = h.battery_mv ?? "—";
  const spin = h.pose?.spinning ? "spin" : "hold";
  return [
    `up  ${ip}  rssi ${rssi}  ${mv} mV`,
    `yaw ${yaw}  pitch ${pitch}  ${spin}`,
    `udp ${h.udp_rx} rx  ${h.udp_drops} drop  cam ${h.camera}`,
  ].join("\n");
}

function AngleSlider(props: {
  label: string;
  value: number;
  min: number;
  max: number;
  onChange: (value: number) => void;
  onChangeEnd?: (value: number) => void;
}) {
  return (
    <View class="gap-1">
      <Text class="text-sm text-muted-foreground">
        {props.label} {props.value}
      </Text>
      <Slider
        value={props.value}
        min={props.min}
        max={props.max}
        step={1}
        class="h-6"
        trackClass="h-6 justify-center"
        indicatorClass="h-1.5 rounded-full bg-muted"
        rangeClass="rounded-full bg-primary"
        thumbClass="size-4 rounded-full border border-border bg-background"
        onChange={(event) =>
          props.onChange(typeof event.value === "number" ? event.value : event.value[0])
        }
        onChangeEnd={(event) =>
          props.onChangeEnd?.(typeof event.value === "number" ? event.value : event.value[0])
        }
      />
    </View>
  );
}

function App() {
  const host = signal(DEFAULT_HOST);
  const status = signal("down");
  const error = signal("");
  const muted = signal(false);
  const yaw = signal(0);
  const pitch = signal(45);
  const red = signal(0);
  const green = signal(255);
  const blue = signal(0);
  const stillSrc = signal("");
  const stillMeta = signal("");
  const wide = () => windowSize().width >= 720;

  session.onHealth((h) => {
    status.set(formatHealth(h));
    if (h?.pose) {
      yaw.set(h.pose.yaw_deg);
      pitch.set(h.pose.pitch_deg);
    }
  });

  effect(() => {
    void Storage.getItem(HOST_KEY).then((saved) => {
      if (saved && saved.trim()) {
        host.set(saved.trim());
      }
    });
  });

  cleanup(() => {
    const src = stillSrc();
    if (src.startsWith("blob:")) {
      URL.revokeObjectURL(src);
    }
    session.disconnect();
  });

  function fail(e: unknown) {
    error.set(hopCode(e));
  }

  async function connect() {
    error.set("");
    try {
      const next = host().trim() || DEFAULT_HOST;
      host.set(next);
      await Storage.setItem(HOST_KEY, next);
      await session.connect(next);
    } catch (e) {
      fail(e);
    }
  }

  async function lookNow() {
    error.set("");
    try {
      const pose = await session.look(yaw(), pitch());
      yaw.set(pose.yaw_deg);
      pitch.set(pose.pitch_deg);
    } catch (e) {
      fail(e);
    }
  }

  async function home() {
    error.set("");
    try {
      const pose = await session.home();
      yaw.set(pose.yaw_deg);
      pitch.set(pose.pitch_deg);
    } catch (e) {
      fail(e);
    }
  }

  async function stop() {
    error.set("");
    try {
      const pose = await session.stop();
      yaw.set(pose.yaw_deg);
      pitch.set(pose.pitch_deg);
    } catch (e) {
      fail(e);
    }
  }

  async function spin(vel: number) {
    error.set("");
    try {
      await session.spin(vel);
    } catch (e) {
      fail(e);
    }
  }

  async function rgbApply() {
    error.set("");
    try {
      await session.rgb(red(), green(), blue());
    } catch (e) {
      fail(e);
    }
  }

  async function still() {
    error.set("");
    stillMeta.set("capturing…");
    try {
      const jpeg = await session.still();
      const prev = stillSrc();
      stillSrc.set(URL.createObjectURL(new Blob([jpeg], { type: "image/jpeg" })));
      if (prev.startsWith("blob:")) {
        URL.revokeObjectURL(prev);
      }
      stillMeta.set(`${jpeg.byteLength} B VGA`);
    } catch (e) {
      stillMeta.set("");
      fail(e);
    }
  }

  async function ptt(on: boolean) {
    error.set("");
    try {
      await session.ptt(on);
    } catch (e) {
      fail(e);
    }
  }

  function disconnect() {
    error.set("");
    session.disconnect();
    status.set("down");
  }

  return (
    <View class="flex-1 bg-background pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]">
      <PcmIo muted={muted()} />
      <View
        class="flex-1 gap-4 p-6"
        style={{ flexDirection: wide() ? "row" : "column" }}
      >
        <View class="min-w-[320px] flex-1 gap-2">
          <Text class="text-2xl font-semibold text-foreground">Stack-chan</Text>
          <Text class="text-sm text-muted-foreground">{status()}</Text>
          {error() ? <Text class="text-red-500">{error()}</Text> : null}
          <LiveJpeg />
          {stillSrc() ? (
            <Image
              src={stillSrc()}
              class="w-full rounded-lg bg-muted"
              style={{ aspectRatio: 4 / 3, objectFit: "contain" }}
            />
          ) : null}
          {stillMeta() ? (
            <Text class="text-sm text-muted-foreground">{stillMeta()}</Text>
          ) : null}
        </View>
        <Scroll
          class="gap-3"
          style={{ width: wide() ? 320 : undefined, flexShrink: 0 }}
        >
          <Input
            class="rounded-md border border-border bg-background px-3 py-2 text-foreground"
            value={host()}
            placeholder={DEFAULT_HOST}
            onChange={(event) => host.set(event.value)}
          />
          <Text class="text-xs text-muted-foreground">
            Direct hop. Stop stackchan-host serve on this device first.
          </Text>
          <View class="flex-row flex-wrap gap-2">
            <Badge label="Connect" onPress={() => void connect()} />
            <Badge label="Disconnect" onPress={disconnect} />
          </View>
          <AngleSlider
            label="Yaw"
            value={yaw()}
            min={-128}
            max={128}
            onChange={(value) => yaw.set(value)}
            onChangeEnd={() => void lookNow()}
          />
          <AngleSlider
            label="Pitch"
            value={pitch()}
            min={5}
            max={85}
            onChange={(value) => pitch.set(value)}
            onChangeEnd={() => void lookNow()}
          />
          <View class="flex-row flex-wrap gap-2">
            <Badge label="Look" onPress={() => void lookNow()} />
            <Badge label="Home" onPress={() => void home()} />
            <Badge label="Stop" onPress={() => void stop()} />
          </View>
          <View class="flex-row flex-wrap gap-2">
            <View
              class="rounded-full bg-primary px-4 py-2"
              onPressDown={() => void spin(-SPIN_VEL)}
              onPressUp={() => void stop()}
            >
              <Text class="text-primary-foreground">Spin L</Text>
            </View>
            <View
              class="rounded-full bg-primary px-4 py-2"
              onPressDown={() => void spin(SPIN_VEL)}
              onPressUp={() => void stop()}
            >
              <Text class="text-primary-foreground">Spin R</Text>
            </View>
          </View>
          <AngleSlider
            label="R"
            value={red()}
            min={0}
            max={255}
            onChange={(value) => red.set(value)}
          />
          <AngleSlider
            label="G"
            value={green()}
            min={0}
            max={255}
            onChange={(value) => green.set(value)}
          />
          <AngleSlider
            label="B"
            value={blue()}
            min={0}
            max={255}
            onChange={(value) => blue.set(value)}
          />
          <View
            class="h-8 rounded-md border border-border"
            style={{
              backgroundColor: `rgb(${red()}, ${green()}, ${blue()})`,
            }}
          />
          <Badge label="RGB" onPress={() => void rgbApply()} />
          <View class="flex-row flex-wrap gap-2">
            <Badge
              label={muted() ? "Unmute" : "Mute"}
              onPress={() => muted.set(!muted())}
            />
            <View
              class="rounded-full bg-primary px-4 py-2"
              onPressDown={() => void ptt(true)}
              onPressUp={() => void ptt(false)}
            >
              <Text class="text-primary-foreground">PTT</Text>
            </View>
            <Badge label="Still" onPress={() => void still()} />
          </View>
        </Scroll>
      </View>
    </View>
  );
}

mount(() => (
  <Window id="main" title="Stack-chan">
    {App}
  </Window>
));
