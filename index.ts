import { review } from "./review";
import { DEFAULT_THRESHOLD, searchImages, updateReport, writeReports } from "./similar";
import { resolve } from "node:path";
import { parseArgs } from "node:util";

const usage =
  "用法：bun index.ts dedupe <文件夹> [--threshold 96] [--safe]\n或：bun index.ts similar <文件或文件夹> [--threshold 96] [--json similar-report.json] [--html similar-report.html] [--no-rename] [--jobs 8] [--refresh]\n或：bun index.ts update <similar-report.json> [--html similar-report.html] [--all]\n或：bun index.ts review <文件夹> <matches.jsonl>\n阈值范围 0–100，越高越严格。";

async function main([command, ...args]: string[]): Promise<number> {
  if (command === "--help" || command === "-h") {
    console.log(usage);
    return 0;
  }
  if (command === "review") {
    if (args.length !== 2) throw new Error(usage);
    await review(args[0]!, args[1]!);
    return 0;
  }
  if (command === "similar") {
    const { values, positionals } = parseArgs({
      args,
      allowPositionals: true,
      options: {
        threshold: { type: "string" },
        json: { type: "string" },
        html: { type: "string" },
        "no-rename": { type: "boolean" },
        jobs: { type: "string" },
        refresh: { type: "boolean" },
        help: { type: "boolean", short: "h" },
      },
    });
    if (values.help) {
      console.log(usage);
      return 0;
    }
    const [input] = positionals;
    if (!input || positionals.length !== 1) throw new Error(usage);
    const threshold = Number(values.threshold ?? DEFAULT_THRESHOLD);
    if (
      values.threshold?.trim() === "" ||
      !Number.isFinite(threshold) ||
      threshold < 0 ||
      threshold > 100
    )
      throw new Error("--threshold 应为 0 到 100 的数字");
    const jsonPath = values.json ?? "similar-report.json";
    const htmlPath = values.html ?? "similar-report.html";
    const report = await searchImages(input, {
      threshold,
      rename: !values["no-rename"],
      jobs: values.jobs === undefined ? undefined : Number(values.jobs),
      refresh: values.refresh,
      reportPaths: [jsonPath, htmlPath],
    });
    await writeReports(report, jsonPath, htmlPath);
    console.error(`搜图报告已写入 ${resolve(jsonPath)} 和 ${resolve(htmlPath)}`);
    const failed = report.items.some(
      (item) => item.status === "error" || item.candidates.some((candidate) => candidate.error),
    );
    return failed ? 2 : 0;
  }
  if (command === "update") {
    const { values, positionals } = parseArgs({
      args,
      allowPositionals: true,
      options: {
        html: { type: "string" },
        all: { type: "boolean" },
        help: { type: "boolean", short: "h" },
      },
    });
    if (values.help) {
      console.log(usage);
      return 0;
    }
    const [reportPath] = positionals;
    if (!reportPath || positionals.length !== 1) throw new Error(usage);
    const result = await updateReport(reportPath, {
      all: values.all,
      htmlPath: values.html,
    });
    console.error(`高清图更新 ${result.updated} 张，失败 ${result.failed} 张`);
    return result.failed ? 2 : 0;
  }
  if (command !== "dedupe") throw new Error(usage);

  const { values, positionals } = parseArgs({
    args,
    allowPositionals: true,
    options: {
      "safe": { type: "boolean" },
      threshold: { type: "string", default: "96" },
      help: { type: "boolean", short: "h" },
    },
  });
  if (values.help) {
    console.log(usage);
    return 0;
  }
  const [directory] = positionals;
  if (!directory || positionals.length !== 1) throw new Error(usage);

  const threshold = Number(values.threshold);
  if (
    !values.threshold.trim() ||
    !Number.isFinite(threshold) ||
    threshold < 0 ||
    threshold > 100
  ) {
    throw new Error("--threshold 应为 0 到 100 的数字");
  }
  const worker = Bun.spawn(
    [
      "cargo",
      "run",
      "--release",
      "--locked",
      "--quiet",
      "--",
      resolve(directory),
      String(threshold),
      ...(values["safe"] ? [] : ["--fast"]),
    ],
    { cwd: import.meta.dir, stdout: "inherit", stderr: "inherit" },
  );
  return await worker.exited;
}

try {
  process.exitCode = await main(Bun.argv.slice(2));
} catch (error) {
  console.error(error instanceof Error ? error.message : error);
  process.exitCode = 1;
}
