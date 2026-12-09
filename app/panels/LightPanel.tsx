import { Text, View, type Signal } from "nsh";
import { RGB_PRESETS } from "../constants";
import { hex } from "../format";
import { ActionButton } from "../ui/ActionButton";
import { FieldSlider } from "../ui/FieldSlider";
import { SectionLabel } from "../ui/SectionLabel";
import { Swatch } from "../ui/Swatch";

export function LightPanel(props: {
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
