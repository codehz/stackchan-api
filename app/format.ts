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

/** Knob height for a pitch: −1 at 85°, 0 at 45°, 1 at 5°. */
export function pitchToNy(pitch: number): number {
  return ((pitch - PITCH_MAX) / (PITCH_MIN - PITCH_MAX)) * 2 - 1;
}

export function numeric(value: number | [number, number]): number {
  return typeof value === "number" ? value : value[0];
}

export function hex(r: number, g: number, b: number): string {
  const part = (n: number) =>
    Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, "0");
  return `#${part(r)}${part(g)}${part(b)}`;
}

export function rgb(color: string): [number, number, number] {
  const match = /^#?([0-9a-f]{6})(?:[0-9a-f]{2})?$/i.exec(color.trim());
  if (!match) {
    return [0, 0, 0];
  }
  const value = parseInt(match[1], 16);
  return [(value >> 16) & 255, (value >> 8) & 255, value & 255];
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
