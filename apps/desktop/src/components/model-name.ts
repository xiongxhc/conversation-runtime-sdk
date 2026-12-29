/** A model identifier such as `qwen4-35b-chat:latest`, as a person would say it: "Qwen4 35B Chat". */
export function modelName(id: string): string {
  const base = id.slice(id.lastIndexOf("/") + 1).replace(/:latest$/, "");
  const words = base.split(/[-_:\s]+/).filter(Boolean).map((word) =>
    /^\d+(\.\d+)?[bm]$/i.test(word)
      ? word.toUpperCase()
      : `${word.charAt(0).toUpperCase()}${word.slice(1)}`);
  return words.join(" ") || id;
}
