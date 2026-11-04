import { readdir, readFile } from "node:fs/promises";
import path from "node:path";
import { stdout } from "node:process";
import { fileURLToPath } from "node:url";

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const assetsDirectory = path.join(projectRoot, "dist", "assets");
const cssFiles = (await readdir(assetsDirectory))
  .filter((file) => file.endsWith(".css"))
  .sort();

if (cssFiles.length === 0) {
  throw new Error(`No generated CSS found in ${assetsDirectory}`);
}

const generatedCss = (await Promise.all(cssFiles.map((file) => readFile(path.join(assetsDirectory, file), "utf8")))).join("\n");
const escapeSelectorClass = (value) => {
  const escapedCharacters = new Set(["\\", ":", "/", "[", "]", ".", "%", "#", "(", ")"]);
  return [...value].map((character) => escapedCharacters.has(character) ? `\\${character}` : character).join("");
};

const requiredUtilities = [
  "bg-surface-primary",
  "bg-surface-secondary/80",
  "text-text-primary",
  "text-claw-400",
  "animate-slide-down",
  "min-h-11",
  "min-w-11",
  "md:translate-x-0",
  "dark:bg-claw-400",
  "has-[:focus-visible]:ring-2",
  "max-h-72",
  "overscroll-contain",
];

const missingUtilities = requiredUtilities.filter((utility) => !generatedCss.includes(`.${escapeSelectorClass(utility)}`));
if (missingUtilities.length > 0) {
  throw new Error(`Tailwind output is missing required utilities: ${missingUtilities.join(", ")}`);
}

if (generatedCss.includes("@tailwind") || generatedCss.includes("<alpha-value>")) {
  throw new Error("Generated CSS still contains a legacy Tailwind marker or alpha placeholder");
}

stdout.write(`Tailwind output contract passed (${cssFiles.length} CSS asset${cssFiles.length === 1 ? "" : "s"})\n`);
