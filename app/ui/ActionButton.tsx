import { Text } from "nsh";
import { Button } from "nsh/base";
import { TONE, type Tone } from "../constants";

export function ActionButton(props: {
  label: string;
  onPress: () => void;
  tone?: Tone;
  disabled?: boolean;
  busy?: boolean;
  class?: string;
}) {
  return (
    <Button
      class={`flex-row items-center justify-center gap-2 rounded-xl border px-4 py-2.5 ${TONE[props.tone ?? "ghost"]} ${props.class ?? ""}`}
      disabled={props.disabled}
      busy={props.busy}
      activeStyle={{ opacity: 0.75 }}
      onPress={props.onPress}
    >
      <Text class="text-sm font-medium">{props.label}</Text>
    </Button>
  );
}
