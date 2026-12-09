import { View, type Signal } from "nsh";
import { PITCH_MAX, PITCH_MIN } from "../constants";
import { ActionButton } from "../ui/ActionButton";
import { FieldSlider } from "../ui/FieldSlider";
import { SectionLabel } from "../ui/SectionLabel";
import { Joystick } from "./Joystick";

export function PosePanel(props: {
  yaw: Signal<number>;
  pitch: Signal<number>;
  knobX: Signal<number>;
  knobY: Signal<number>;
  stickHeld: Signal<boolean>;
  onLook: () => void;
  onHome: () => void;
  onStop: () => void;
  onStickSize: (width: number, height: number) => void;
  onStickDown: (x: number, y: number) => void;
  onStickMove: (x: number, y: number) => void;
  onStickUp: () => void;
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
          min={PITCH_MIN}
          max={PITCH_MAX}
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
        <Joystick
          nx={props.knobX}
          ny={props.knobY}
          pitch={props.pitch}
          held={props.stickHeld}
          onSize={props.onStickSize}
          onDown={props.onStickDown}
          onMove={props.onStickMove}
          onUp={props.onStickUp}
        />
      </View>
    </View>
  );
}
