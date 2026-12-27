import { describe, expect, it } from "@rstest/core";
import { parseBatchKeyInput } from "./keyBatchParser";

describe("parseBatchKeyInput", () => {
  it("parses newline, comma, semicolon, comments, Bearer prefixes, and named lines", () => {
    const raw = `
      # comment line
      // another comment
      sk-proj-1111111111, "sk-proj-2222222222"; Bearer sk-proj-3333333333
      Primary: sk-proj-4444444444
      backup_1=sk-proj-5555555555
      Team Key\tsk-proj-6666666666
      Pool A | sk-proj-7777777777
      sk-proj-1111111111
    `;
    const result = parseBatchKeyInput(raw);
    expect(result.duplicateCount).toBe(1);
    expect(result.items).toEqual([
      { secret: "sk-proj-1111111111" },
      { secret: "sk-proj-2222222222" },
      { secret: "sk-proj-3333333333" },
      { name: "Primary", secret: "sk-proj-4444444444" },
      { name: "backup_1", secret: "sk-proj-5555555555" },
      { name: "Team Key", secret: "sk-proj-6666666666" },
      { name: "Pool A", secret: "sk-proj-7777777777" },
    ]);
  });

  it("handles empty input cleanly", () => {
    expect(parseBatchKeyInput("   \n# only comment\n")).toEqual({
      items: [],
      duplicateCount: 0,
    });
  });
});
