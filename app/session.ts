import { Session } from "stackchan-native";

/** One process, one device: every view shares the hop session. */
export const session = new Session();
