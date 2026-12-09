import { Text, View } from "nsh";
import { LiveJpeg, StillJpeg } from "stackchan-native";
import { ActionButton } from "../ui/ActionButton";

export function PreviewStage(props: {
  linked: () => boolean;
  connecting: () => boolean;
  state: () => string;
  dot: () => string;
  pttOn: () => boolean;
  capturing: () => boolean;
  stillOpen: () => boolean;
  wide: () => boolean;
  height: () => number;
  onConnect: () => void;
}) {
  return (
    <View
      testID="preview-stage"
      class="relative min-h-0 overflow-hidden bg-black"
      style={props.wide() ? { flex: 1 } : { height: props.height() }}
    >
      <View style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}>
        <LiveJpeg class="w-full h-full" style={{ backgroundColor: "#000000" }} />
      </View>

      {!props.linked() && !props.connecting() ? (
        <View
          class="items-center justify-center gap-3 px-8"
          style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}
        >
          <View class="rounded-full bg-black/45 px-3 py-1.5">
            <Text class="text-sm text-white/80">No camera feed</Text>
          </View>
          <ActionButton label="Connect" tone="primary" onPress={props.onConnect} />
        </View>
      ) : null}

      {props.connecting() ? (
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
        <View class={`size-1.5 rounded-full ${props.dot()}`} />
        <Text class="text-[11px] font-medium text-white/90">{props.state()}</Text>
      </View>

      {props.pttOn() ? (
        <View
          class="flex-row items-center gap-1.5 rounded-full bg-destructive px-2.5 py-1"
          style={{ position: "absolute", top: 12, right: 12 }}
        >
          <Text class="text-[11px] font-semibold text-white">Talking</Text>
        </View>
      ) : null}

      {props.capturing() && !props.stillOpen() ? (
        <View
          class="items-center justify-center"
          style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}
        >
          <View class="rounded-full bg-black/45 px-3 py-1.5">
            <Text class="text-sm text-white/80">Capturing…</Text>
          </View>
        </View>
      ) : null}

      {props.stillOpen() ? (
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
}
