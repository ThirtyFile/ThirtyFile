// What a folder holds that isn't shown (single-user mode, #747): the note above the list says how many and why, and
// leaves out the hidden files while they are hidden.
import { act } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, test } from "vite-plus/test";
import { LeftOutNote, leftOutShown } from "@/components/explorer/ShortcutBar";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const found = {
  left_out: [
    { name: ".cache-link", reason: "link" as const },
    { name: "outside", reason: "link" as const },
    { name: "pipe", reason: "other" as const },
  ],
  left_out_total: 4,
};

describe("what a folder holds that isn't shown", () => {
  test("counts all of it, less the hidden files while they are hidden", () => {
    expect(leftOutShown(found).total).toBe(4);
    const hidden = leftOutShown(found, true);
    expect(hidden.total).toBe(3);
    expect(hidden.named.map((n) => n.name)).toEqual(["outside", "pipe"]);
    expect(leftOutShown(undefined)).toEqual({ named: [], total: 0 });
  });

  test("says how many and why, with the names on hover", async () => {
    const box = document.createElement("div");
    const root = createRoot(box);
    await act(async () => root.render(<LeftOutNote {...leftOutShown(found, true)} />));
    const note = box.querySelector("[role=note]")!;
    expect(note.textContent).toBe("3 items here aren't shown: links to places outside the folders shown and items that are neither files nor folders");
    expect(note.getAttribute("title")).toBe("outside and pipe …");
    act(() => root.unmount());
  });
});
