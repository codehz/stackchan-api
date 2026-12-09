import { Text, View } from "nsh";

export function Stat(props: { label: string; value: string }) {
  return (
    <View class="flex-row items-center justify-between gap-4 border-b border-border py-2.5">
      <Text class="text-xs text-muted-foreground">{props.label}</Text>
      <Text class="text-xs font-medium tabular-nums text-foreground">{props.value}</Text>
    </View>
  );
}
