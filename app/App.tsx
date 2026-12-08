import { mount, signal, Text, View } from "nsh";
import { Window } from "nsh/desktop";
import { Badge, Counter, Format } from "stackchan-native";

// Count lives in Rust (`ext/stackchan-native`). Hop `Session` is the next step.
const counter = new Counter();

function App() {
  const count = signal(counter.count);
  return (
    <View class="flex-1 items-center justify-center gap-4 bg-background p-6 pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]">
      <Text class="text-2xl font-semibold text-foreground">Stack-chan</Text>
      <Text class="text-muted-foreground">nshm ok · hop Session next</Text>
      <Text class="text-foreground">
        {count() ? `Pressed ${Format.times(count())}` : "Not pressed yet"}
      </Text>
      <Badge label="Press me" onPress={() => count.set(counter.increment())} />
    </View>
  );
}

mount(() => (
  <Window id="main" title="Stack-chan">
    {App}
  </Window>
));
