import { Text, View } from "nsh";
import { Slider } from "nsh/base";
import { numeric } from "../format";

export function FieldSlider(props: {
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
