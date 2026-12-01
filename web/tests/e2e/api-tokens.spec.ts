// Someone makes an API token, a program uses it within its permissions, and removing it stops the program.
import { expect, test } from "@playwright/test";
import { answer, makeFolder, signInAsNewUser, unique, USER_PASSWORD } from "./helpers";

test("an API token does what it was given, names itself in the history, and stops when removed", async ({ page, request }) => {
  const username = await signInAsNewUser(page, "apitoken");
  await page.goto("/files");
  await page.getByRole("button", { name: username, exact: true }).click();
  await page.getByRole("menuitem", { name: "API tokens", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "API tokens" });
  const name = `Assistant ${unique()}`;
  await dialog.getByLabel("Name", { exact: true }).fill(name);
  await dialog.getByLabel("Your current password").fill(`${USER_PASSWORD}-2`);
  await dialog.getByLabel("Access", { exact: true }).selectOption("write");
  const created = answer(page, "POST", "/api/auth/api-tokens");
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  const token = (await (await created).json()).token as string;
  await expect(dialog.getByLabel("API token", { exact: true })).toHaveAttribute("type", "password");
  await expect(dialog.getByText("Read and change files", { exact: true }).last()).toBeVisible();

  // The program has no session of its own: only the token signs it in
  const headers = { Authorization: `Bearer ${token}` };
  const id = await makeFolder(page, "For the assistant");
  const renamed = await request.patch(`/api/nodes/${id}`, { headers, data: { name: "Renamed by the assistant" } });
  expect(renamed.ok()).toBe(true);
  const refused = await request.post("/api/nodes/trash", { headers, data: { ids: [id] } });
  expect(refused.status()).toBe(403);
  expect((await refused.json()).code).toBe("token_permission");
  // Share links need a sharing permission; the account's own settings stay for a browser
  const shares = await request.get("/api/shares", { headers });
  expect(shares.status()).toBe(403);
  expect((await shares.json()).code).toBe("token_permission");
  expect((await request.get("/api/auth/sessions", { headers })).status()).toBe(401);
  const history = await (await page.request.get(`/api/nodes/${id}/activity`)).json();
  // (the folder was made in the browser's session, the rename by the token)
  const entry = history.find((h: { action: string }) => h.action === "rename");
  expect(entry.detail).toContain(`through API token ${name}`);

  await dialog.getByRole("button", { name: "Done", exact: true }).click();
  const removed = answer(page, "DELETE", /^\/api\/auth\/api-tokens\/[^/]+$/);
  await dialog.getByRole("button", { name: "Remove" }).click();
  expect((await removed).ok()).toBe(true);
  await expect(dialog.getByText("You have no API tokens.")).toBeVisible();
  expect((await request.get("/api/auth/me", { headers })).status()).toBe(401);
});
