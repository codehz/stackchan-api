import { Text, View, type Signal } from "nsh";
import { Button } from "nsh/base";
import { TABS, type Tab } from "../constants";

export function TabBar(props: { tab: Signal<Tab> }) {
  return (
    <View class="p-4 pb-2">
      <View class="flex-row rounded-xl bg-muted p-1">
        {TABS.map((entry) => (
          <Button
            class={`flex-1 items-center justify-center rounded-lg py-2 ${
              props.tab() === entry.value ? "bg-background shadow-sm" : ""
            }`}
            selected={props.tab() === entry.value}
            activeStyle={{ opacity: 0.8 }}
            onPress={() => props.tab.set(entry.value)}
          >
            <Text
              class={`text-xs font-semibold ${
                props.tab() === entry.value ? "text-foreground" : "text-muted-foreground"
              }`}
            >
              {entry.label}
            </Text>
          </Button>
        ))}
      </View>
    </View>
  );
}
