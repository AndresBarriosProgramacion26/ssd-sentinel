import { test } from "node:test";
import assert from "node:assert/strict";
import { buildBenchPreset } from "../src/state/presets.ts";

test("buildBenchPreset configures quick read-only and full NVMe vs standard profiles", () => {
  assert.deepEqual(buildBenchPreset("quick", { type: "NVMe SSD", interface: "1.4" }), {
    profile: "standard",
    size_mib: 256,
    repeats: 1,
    mode: "read",
    seconds: 5,
    interval: 0,
    data: "random",
    row: "all",
  });

  assert.deepEqual(buildBenchPreset("full", { type: "NVMe SSD", interface: "1.4" }), {
    profile: "nvme",
    size_mib: 1024,
    repeats: 3,
    mode: "both",
    seconds: 10,
    interval: 0,
    data: "random",
    row: "all",
  });

  // Detects NVMe even via interface when type string omits NVMe.
  assert.equal(buildBenchPreset("full", { type: "SSD", interface: "NVMe PCIe 4.0" }).profile, "nvme");

  assert.deepEqual(buildBenchPreset("full", { type: "SATA SSD", interface: "SATA/600" }), {
    profile: "standard",
    size_mib: 1024,
    repeats: 3,
    mode: "both",
    seconds: 10,
    interval: 0,
    data: "random",
    row: "all",
  });

  assert.equal(buildBenchPreset("full", undefined).profile, "standard");
});
