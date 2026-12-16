import { describe, expect, it } from "vitest";

import { picturePath } from "../src/terminal/clipboard.ts";

describe("the path of a pasted picture", () => {
  it("is typed as it is where nothing in it needs quoting", () => {
    expect(picturePath("/mnt/c/Users/me/AppData/Local/Temp/lume-pasted/pasted-1.png", true)).toBe(
      "/mnt/c/Users/me/AppData/Local/Temp/lume-pasted/pasted-1.png",
    );
    expect(
      picturePath("C:\\Users\\me\\AppData\\Local\\Temp\\lume-pasted\\pasted-1.png", false),
    ).toBe("C:\\Users\\me\\AppData\\Local\\Temp\\lume-pasted\\pasted-1.png");
  });

  it("is quoted for its shell where it has a space or a quote", () => {
    expect(picturePath("/mnt/c/Users/Jo Ann/pasted-1.png", true)).toBe(
      "'/mnt/c/Users/Jo Ann/pasted-1.png'",
    );
    expect(picturePath("/mnt/c/Users/O'Neil/pasted-1.png", true)).toBe(
      "'/mnt/c/Users/O'\\''Neil/pasted-1.png'",
    );
    expect(picturePath("C:\\Users\\Jo Ann\\pasted-1.png", false)).toBe(
      '"C:\\Users\\Jo Ann\\pasted-1.png"',
    );
  });
});
