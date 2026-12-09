import { Text, View, type Signal } from "nsh";
import type { Health } from "stackchan-native";
import { signalPercent, uptime } from "../format";
import { Stat } from "../ui/Stat";

export function InfoPanel(props: {
  health: Signal<Health | null>;
  host: Signal<string>;
  linked: () => boolean;
  connecting: () => boolean;
  target: () => string;
}) {
  const h = () => props.health();
  return (
    <View class="gap-1">
      <Stat
        label="Connection"
        value={props.linked() ? "linked" : props.connecting() ? "connecting" : "offline"}
      />
      <Stat label="Host" value={h()?.wifi.ip ?? (props.target() || props.host())} />
      <Stat label="Wi-Fi" value={h()?.wifi.ssid ?? "—"} />
      <Stat label="Signal" value={signalPercent(h()?.wifi.rssi)} />
      <Stat label="Battery" value={h()?.battery_mv != null ? `${h()?.battery_mv} mV` : "—"} />
      <Stat
        label="Pose"
        value={
          h()?.pose
            ? `${h()?.pose?.yaw_deg}° / ${h()?.pose?.pitch_deg}°${h()?.pose?.spinning ? " · spinning" : ""}`
            : "—"
        }
      />
      <Stat label="Camera" value={h()?.camera ?? "—"} />
      <Stat
        label="Audio"
        value={
          h()
            ? `${h()?.audio.uplink ? "uplink" : "silent"}${h()?.audio.ptt ? " · ptt" : ""}`
            : "—"
        }
      />
      <Stat
        label="UDP"
        value={h() ? `${h()?.udp_rx} rx · ${h()?.udp_drops} drop` : "—"}
      />
      <Stat label="Uptime" value={h() ? uptime(h()!.uptime_ms) : "—"} />
      <Text class="pt-3 text-[11px] text-muted-foreground">
        One hop peer per device. Another client's hello kicks this session.
      </Text>
    </View>
  );
}
