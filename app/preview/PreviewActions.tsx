import { Text, View } from "nsh";
import { Button } from "nsh/base";
import { ActionButton } from "../ui/ActionButton";

export function PreviewActions(props: {
  stillOpen: () => boolean;
  capturing: () => boolean;
  copying: () => boolean;
  copyDone: () => boolean;
  saving: () => boolean;
  saveDone: () => boolean;
  muted: () => boolean;
  pttOn: () => boolean;
  onSnapshot: () => void;
  onCopy: () => void;
  onSave: () => void;
  onClose: () => void;
  onToggleMute: () => void;
  onPtt: (on: boolean) => void;
}) {
  return (
    <View testID="preview-actions" class="gap-2 border-t border-border p-2.5">
      {props.stillOpen() ? (
        <View class="flex-row items-center gap-2">
          <ActionButton
            label={props.copying() ? "Copying…" : props.copyDone() ? "Copied" : "Copy"}
            busy={props.copying()}
            disabled={props.copying() || props.saving()}
            class="flex-1"
            onPress={props.onCopy}
          />
          <ActionButton
            label={props.saving() ? "Saving…" : props.saveDone() ? "Saved" : "Save"}
            tone="primary"
            busy={props.saving()}
            disabled={props.copying() || props.saving()}
            class="flex-1"
            onPress={props.onSave}
          />
          <ActionButton label="Close" class="flex-1" onPress={props.onClose} />
        </View>
      ) : (
        <View class="flex-row items-center gap-2">
          <ActionButton
            label={props.muted() ? "Unmute" : "Mute"}
            tone="ghost"
            onPress={props.onToggleMute}
          />
          <ActionButton
            label={props.capturing() ? "Capturing…" : "Snapshot"}
            tone="primary"
            busy={props.capturing()}
            class="flex-1"
            onPress={props.onSnapshot}
          />
          <Button
            class="flex-1 flex-row items-center justify-center rounded-xl bg-destructive px-4 py-2.5"
            activeStyle={{ opacity: 0.75 }}
            onPressDown={() => props.onPtt(true)}
            onPressUp={() => props.onPtt(false)}
          >
            <Text class="text-sm font-semibold text-white">
              {props.pttOn() ? "Release to stop" : "Hold to talk"}
            </Text>
          </Button>
        </View>
      )}
    </View>
  );
}
