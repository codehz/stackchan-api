import { Text, View, type Signal } from "nsh";
import { ColorArea, ColorField, ColorPicker, ColorSlider, ColorSwatch } from "nsh/base";
import { RGB_PRESETS } from "../constants";
import { hex, rgb } from "../format";
import { ActionButton } from "../ui/ActionButton";
import { SectionLabel } from "../ui/SectionLabel";

export function LightPanel(props: {
  red: Signal<number>;
  green: Signal<number>;
  blue: Signal<number>;
  onApply: () => void;
  onPreset: (color: [number, number, number]) => void;
}) {
  const current = () => hex(props.red(), props.green(), props.blue());

  function pick(color: string) {
    const [r, g, b] = rgb(color);
    props.red.set(r);
    props.green.set(g);
    props.blue.set(b);
  }

  return (
    <View class="gap-5">
      <View class="flex-row items-center gap-3 rounded-2xl border border-border bg-card p-3">
        <ColorSwatch class="size-12 rounded-full border border-border" color={current()} />
        <View class="flex-1 gap-0.5">
          <Text class="text-sm font-semibold text-foreground">Face light</Text>
          <Text class="text-xs tabular-nums text-muted-foreground">{current()}</Text>
        </View>
        <ActionButton label="Apply" tone="primary" onPress={props.onApply} />
      </View>
      <ColorPicker value={current()} format="hex" onChange={(event) => pick(event.value)}>
        <View class="gap-4">
          <ColorArea
            class="h-48"
            panelClass="rounded-2xl"
            thumbClass="size-5 rounded-full border-2 border-white shadow-md"
            accessibilityLabel="Saturation and brightness"
          />
          <ColorSlider
            channel="hue"
            class="h-7"
            trackClass="h-3 rounded-full"
            thumbClass="size-5 rounded-full border-2 border-white shadow-md"
            fillThumb
            accessibilityLabel="Hue"
          />
          <ColorField
            format="hex"
            class="rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground"
            placeholder="#rrggbb"
            accessibilityLabel="Hex color"
          />
        </View>
      </ColorPicker>
      <View class="gap-2">
        <SectionLabel>Presets</SectionLabel>
        <View class="flex-row flex-wrap gap-2">
          {RGB_PRESETS.map((color) => (
            <ColorSwatch
              color={hex(color[0], color[1], color[2])}
              class="size-9 rounded-full border border-border selected:border-2 selected:border-foreground"
              onPress={() => props.onPreset(color)}
            />
          ))}
        </View>
      </View>
    </View>
  );
}
