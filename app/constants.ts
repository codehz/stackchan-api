export const HOST_KEY = "stackchan.host";
export const DEFAULT_HOST = "stackchan.local";

export const STICK_DEAD = 0.08;
export const YAW_MAX = 1000;
export const PITCH_MIN = 5;
export const PITCH_MAX = 85;
export const DRIVE_INTERVAL = 50;
export const WIDE_MIN = 860;
export const FLASH_MS = 1500;
export const TOAST_TIMEOUT = 4000;
export const TOAST_POLL = 100;

export type Tab = "pose" | "light" | "info";
export type Tone = "primary" | "ghost" | "quiet";

export const TABS: { value: Tab; label: string }[] = [
  { value: "pose", label: "Pose" },
  { value: "light", label: "Light" },
  { value: "info", label: "Info" },
];

export const RGB_PRESETS: [number, number, number][] = [
  [255, 255, 255],
  [255, 148, 36],
  [255, 48, 64],
  [64, 220, 128],
  [64, 128, 255],
  [0, 0, 0],
];

export const TONE: Record<Tone, string> = {
  primary: "bg-primary text-primary-foreground border-transparent",
  ghost: "bg-card text-foreground border-border",
  quiet: "bg-transparent text-muted-foreground border-transparent",
};
