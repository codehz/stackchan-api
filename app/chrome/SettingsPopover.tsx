import { Text, View, type Signal } from "nsh";
import { Button, Input, Popover } from "nsh/base";
import { DEFAULT_HOST } from "../constants";
import { ActionButton } from "../ui/ActionButton";

export function SettingsPopover(props: {
  host: Signal<string>;
  linked: () => boolean;
  connecting: () => boolean;
  target: () => string;
  state: () => string;
  dot: () => string;
  onConnect: () => void;
  onDisconnect: () => void;
}) {
  return (
    <Popover
      placement="bottom"
      align="end"
      trigger={
        <Button
          class="size-9 items-center justify-center rounded-full border border-border bg-card"
          accessibilityLabel="Settings"
          activeStyle={{ opacity: 0.7 }}
        >
          <Text class="text-base text-foreground">⚙</Text>
        </Button>
      }
      popupClass="rounded-2xl border border-border bg-popover p-4 shadow-xl"
      popupStyle={{ width: 300 }}
    >
      <View class="gap-3">
        <View class="gap-1">
          <Text class="text-sm font-semibold text-foreground">Device</Text>
          <Text class="text-xs text-muted-foreground">
            Direct hop. Stop stackchan-host serve before connecting.
          </Text>
        </View>
        <Input
          class="rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground"
          value={props.host()}
          placeholder={DEFAULT_HOST}
          onChange={(event) => props.host.set(String(event.value))}
          onKeyDown={(event) => {
            if (event.key === "Enter") {
              props.onConnect();
            }
          }}
        />
        <View class="flex-row gap-2">
          <ActionButton
            label={props.connecting() ? "Connecting…" : "Connect"}
            tone="primary"
            disabled={props.connecting()}
            busy={props.connecting()}
            class="flex-1"
            onPress={props.onConnect}
          />
          <ActionButton
            label="Disconnect"
            disabled={!props.linked() && !props.connecting()}
            class="flex-1"
            onPress={props.onDisconnect}
          />
        </View>
        <View class="flex-row items-center gap-2">
          <View class={`size-2 rounded-full ${props.dot()}`} />
          <Text class="text-xs text-muted-foreground">
            {props.linked() ? `Linked to ${props.target()}` : props.state()}
          </Text>
        </View>
      </View>
    </Popover>
  );
}
