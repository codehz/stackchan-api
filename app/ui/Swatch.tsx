import { Button } from "nsh/base";

export function Swatch(props: { color: string; onPress: () => void }) {
  return (
    <Button
      class="size-9 items-center justify-center rounded-full border border-border"
      accessibilityLabel={props.color}
      style={{ backgroundColor: props.color }}
      onPress={props.onPress}
    />
  );
}
