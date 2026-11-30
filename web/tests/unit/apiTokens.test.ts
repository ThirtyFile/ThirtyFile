// API tokens: how a token's permissions are named in lists, and what an approval of the Control panel asks for
import { describe, expect, test } from "vite-plus/test";
import { TOKEN_ACCESS, apiTokenAccess } from "@/lib/apiTokens";
import { approvalWhat } from "@/lib/approvals";

describe("API tokens", () => {
  test("a token is named by the most it may do", () => {
    expect(apiTokenAccess(["files.read"])).toBe(TOKEN_ACCESS.read.label);
    expect(apiTokenAccess(["files.read", "admin.read"])).toBe(TOKEN_ACCESS.viewAdmin.label);
    expect(apiTokenAccess(TOKEN_ACCESS.administer.permissions)).toBe(TOKEN_ACCESS.administer.label);
    // Any permission to change the Control panel makes it a token that administers
    expect(apiTokenAccess(["files.read", "admin.read", "admin.storage"])).toBe(TOKEN_ACCESS.administer.label);
  });

  test("tokens for the Control panel are for administrators, and Administer builds on View administration", () => {
    expect(TOKEN_ACCESS.viewAdmin.admin && TOKEN_ACCESS.administer.admin).toBe(true);
    expect(TOKEN_ACCESS.administer.permissions).toEqual(expect.arrayContaining(TOKEN_ACCESS.viewAdmin.permissions));
    expect(
      Object.values(TOKEN_ACCESS)
        .filter((c) => !c.admin)
        .every((c) => c.permissions.every((p) => !p.startsWith("admin."))),
    ).toBe(true);
  });

  test("an approval of the Control panel says what it asks for in words of its own", () => {
    expect(approvalWhat("users.create", "Create an account (not an administrator, and without a password)")).toBe("Create an account");
    expect(approvalWhat("storage.update", undefined)).toBe("Change a storage location");
    // One the page doesn't know is shown with the server's summary
    expect(approvalWhat("something.new", "Do something new")).toBe("Do something new");
  });
});
