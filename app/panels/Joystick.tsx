import { Text, View, type Signal } from "nsh";
import { PITCH_MAX, PITCH_MIN } from "../constants";
import { pitchToNy } from "../format";

export function Joystick(props: {
  nx: Signal<number>;
  ny: Signal<number>;
  pitch: Signal<number>;
  held: Signal<boolean>;
  onSize: (width: number, height: number) => void;
  onDown: (x: number, y: number) => void;
  onMove: (x: number, y: number) => void;
  onUp: () => void;
}) {
  // Down the stick sets an absolute pitch target; up maps to 85°, down to 5°.
  const knobNy = () => (props.held() ? props.ny() : pitchToNy(props.pitch()));
  return (
    <View class="gap-2">
      <View
        testID="stick"
        class="relative h-40 w-full overflow-hidden rounded-xl border border-border bg-muted"
        style={{ cursor: "crosshair" }}
        onLayout={(e) => props.onSize(e.bounds.size.width, e.bounds.size.height)}
        onStartShouldSetResponder={() => true}
        onMoveShouldSetResponder={() => true}
        onResponderGrant={(e) => {
          props.onDown(e.locationX, e.locationY);
          // Claim the touch from the native Scroll on Android (and iOS), so a
          // vertical drag turns into pitch instead of scrolling the panel.
          return true;
        }}
        onResponderMove={(e) => props.onMove(e.locationX, e.locationY)}
        onResponderRelease={() => props.onUp()}
        onResponderTerminate={() => props.onUp()}
        onResponderTerminationRequest={() => false}
      >
        {[25, 50, 75].map((at) => (
          <View
            class="absolute left-0 right-0 h-px bg-border"
            style={{ top: `${at}%`, pointerEvents: "none" }}
          />
        ))}
        <View
          class="absolute top-0 bottom-0 w-px bg-border"
          style={{ left: "50%", pointerEvents: "none" }}
        />
        <View
          testID="stick-knob"
          class="absolute size-9 rounded-full border border-border bg-foreground/20"
          style={{
            left: `${(props.nx() + 1) * 50}%`,
            top: `${(knobNy() + 1) * 50}%`,
            translate: "-50% -50%",
            pointerEvents: "none",
          }}
        />
      </View>
      <Text class="text-[11px] text-muted-foreground">
        Drag left/right to turn, up/down to set pitch ({PITCH_MIN}°–{PITCH_MAX}°). Release
        stops yaw; pitch holds.
      </Text>
    </View>
  );
}
