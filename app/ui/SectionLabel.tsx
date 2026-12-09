import { Text } from "nsh";

export function SectionLabel(props: { children: string }) {
  return (
    <Text class="text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
      {props.children}
    </Text>
  );
}
