import type { Disk } from "../types.ts";

export interface BenchOptions {
  profile: string;
  mode: string;
  size_mib: number;
  repeats: number;
  seconds: number;
  interval: number;
  data: string;
  row: string;
}

export function buildBenchPreset(
  preset: "quick" | "full",
  disk: Pick<Disk, "type" | "interface"> | null | undefined,
): BenchOptions {
  const isNvme = /nvme/i.test(`${disk?.type ?? ""} ${disk?.interface ?? ""}`);
  if (preset === "quick") {
    return {
      profile: "standard",
      size_mib: 256,
      repeats: 1,
      mode: "read",
      seconds: 5,
      interval: 0,
      data: "random",
      row: "all",
    };
  }
  return {
    profile: isNvme ? "nvme" : "standard",
    size_mib: 1024,
    repeats: 3,
    mode: "both",
    seconds: 10,
    interval: 0,
    data: "random",
    row: "all",
  };
}
