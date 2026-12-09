import { PITCH_MAX, PITCH_MIN } from "./constants";

export function hopCode(error: unknown): string {
  if (error && typeof error === "object" && "code" in error) {
    const code = error.code;
    if (typeof code === "string" && code.length > 0) {
      return code;
    }
  }
  return "device";
}

export function numeric(value: number | [number, number]): number {
  return typeof value === "number" ? value : value[0];
}

/** Knob height for a pitch: −1 at the top (85°), 1 at the bottom (5°). */
export function pitchToNy(pitch: number): number {
  return ((pitch - PITCH_MAX) / (PITCH_MIN - PITCH_MAX)) * 2 - 1;
}

export function hex(r: number, g: number, b: number): string {
  const part = (n: number) =>
    Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, "0");
  return `#${part(r)}${part(g)}${part(b)}`;
}

export function uptime(ms: number): string {
  const minutes = Math.floor(ms / 60000);
  if (minutes < 60) {
    return `${minutes} min`;
  }
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

export function signalPercent(rssi: number | null | undefined): string {
  if (rssi == null) {
    return "—";
  }
  return `${rssi} dBm · ${Math.max(0, Math.min(100, 2 * (rssi + 100)))}%`;
}
