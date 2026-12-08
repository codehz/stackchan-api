import { mount, signal, Text, View } from "nsh";
import { Input } from "nsh/base";
import { Window } from "nsh/desktop";
import { Badge, LiveJpeg, PcmIo, Session, type Health } from "stackchan-native";

const session = new Session();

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
  const yaw = h.pose?.yaw_deg ?? "—";
  const pitch = h.pose?.pitch_deg ?? "—";
  const mv = h.battery_mv ?? "—";
  return `up  ${ip}  yaw ${yaw}  pitch ${pitch}  ${mv} mV`;
}

function App() {
  const host = signal("stackchan.local");
  const status = signal("down");
  const error = signal("");
  const muted = signal(false);

  session.onHealth((h) => {
    status.set(formatHealth(h));
  });

  async function connect() {
    error.set("");
    try {
      await session.connect(host());
    } catch (e) {
      error.set(hopCode(e));
    }
  }

  async function home() {
    error.set("");
    try {
      await session.home();
    } catch (e) {
      error.set(hopCode(e));
    }
  }

  async function still() {
    error.set("");
    try {
      await session.still();
    } catch (e) {
      error.set(hopCode(e));
    }
  }

  async function ptt(on: boolean) {
    error.set("");
    try {
      await session.ptt(on);
    } catch (e) {
      error.set(hopCode(e));
    }
  }

  function disconnect() {
    error.set("");
    session.disconnect();
    status.set("down");
  }

  return (
    <View class="flex-1 gap-4 bg-background p-6 pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]">
      <PcmIo muted={muted()} />
      <Text class="text-2xl font-semibold text-foreground">Stack-chan</Text>
      <Text class="text-muted-foreground">{status()}</Text>
      {error() ? <Text class="text-red-500">{error()}</Text> : null}
      <LiveJpeg />
      <Input
        class="rounded-md border border-border bg-background px-3 py-2 text-foreground"
        value={host()}
        placeholder="stackchan.local"
        onChange={(event) => host.set(event.value)}
      />
      <View class="flex-row flex-wrap gap-2">
        <Badge label="Connect" onPress={() => void connect()} />
        <Badge label="Home" onPress={() => void home()} />
        <Badge label="Still" onPress={() => void still()} />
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
        <Badge label="Disconnect" onPress={disconnect} />
      </View>
    </View>
  );
}

mount(() => (
  <Window id="main" title="Stack-chan">
    {App}
  </Window>
));
