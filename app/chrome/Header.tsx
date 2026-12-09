import { Text, View, type Signal } from "nsh";
import { SettingsPopover } from "./SettingsPopover";

export function Header(props: {
  dot: () => string;
  subtitle: () => string;
  host: Signal<string>;
  linked: () => boolean;
  connecting: () => boolean;
  target: () => string;
  state: () => string;
  onConnect: () => void;
  onDisconnect: () => void;
}) {
  return (
    <View class="flex-row items-center gap-3 border-b border-border px-4 py-3">
      <View class="size-9 items-center justify-center rounded-xl bg-primary">
        <Text class="text-base font-bold text-primary-foreground">S</Text>
      </View>
      <View class="flex-1 gap-0.5">
        <Text class="text-base font-semibold text-foreground">Stack-chan</Text>
        <View class="flex-row items-center gap-1.5">
          <View class={`size-1.5 rounded-full ${props.dot()}`} />
          <Text class="text-xs text-muted-foreground" style={{ numberOfLines: 1 }}>
            {props.subtitle()}
          </Text>
        </View>
      </View>
      <SettingsPopover
        host={props.host}
        linked={props.linked}
        connecting={props.connecting}
        target={props.target}
        state={props.state}
        dot={props.dot}
        onConnect={props.onConnect}
        onDisconnect={props.onDisconnect}
      />
    </View>
  );
}
