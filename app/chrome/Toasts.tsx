import { Overlay, Text, View } from "nsh";
import { Button } from "nsh/base";
import { Toast, ToastStack, type ToastEntry } from "nsh/base";

export function Toasts(props: {
  entries: () => ToastEntry[];
  onDismiss: (id: string) => void;
  onCancel: () => void;
  onExpandedChange: (expanded: boolean) => void;
}) {
  return (
    <Overlay
      style={{
        position: "absolute",
        top: 0,
        right: 0,
        bottom: 0,
        left: 0,
        pointerEvents: "box-none",
      }}
    >
      <View
        class="items-center px-4"
        style={{
          position: "absolute",
          top: 0,
          left: 0,
          right: 0,
          paddingTop: "calc(env(safe-area-inset-top) + 12px)",
          pointerEvents: "box-none",
        }}
      >
        <ToastStack
          class="w-full max-w-md"
          placement="topCenter"
          onExpandedChange={(event) => props.onExpandedChange(event.expanded)}
          onCancel={props.onCancel}
        >
          <Each of={props.entries()} key={(entry) => entry.id}>
            {(entry) => (
              <Toast
                class="w-full transition duration-150"
                transitionStatus={entry().status}
                endingClass="opacity-0"
                swipeDirection="up"
                accessibilityLabel={`Error: ${String(entry().value)}`}
                onDismissRequest={() => props.onDismiss(entry().id)}
              >
                <View class="flex-row items-center gap-2 rounded-xl border border-border bg-card px-4 py-2.5 shadow-lg">
                  <View class="size-2 rounded-full bg-destructive" />
                  <Text class="flex-1 text-xs font-medium text-destructive">
                    {String(entry().value)}
                  </Text>
                  <Button
                    class="rounded-full px-2 py-1"
                    activeStyle={{ opacity: 0.6 }}
                    onPress={() => props.onDismiss(entry().id)}
                  >
                    <Text class="text-xs text-muted-foreground">Dismiss</Text>
                  </Button>
                </View>
              </Toast>
            )}
          </Each>
        </ToastStack>
      </View>
    </Overlay>
  );
}
