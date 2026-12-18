import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { json, renderApp, serve } from "@/test/render";
import { ImageTab } from "./image";

async function generateImage(type: string, message: string) {
  serve({
    "GET /v1/models": () => json({ object: "list", data: [] }),
    "POST /v1/images/generations": () => json({ error: { type, message } }, 404),
  });
  renderApp(<ImageTab />);
  await userEvent.type(screen.getByLabelText("Prompt"), "A lighthouse");
  await userEvent.click(screen.getByRole("button", { name: "Generate" }));
}

describe("Playground request errors", () => {
  it.each(["invalid_request_error", "not_found_error"])(
    "shows what a configured provider says when a model is missing (%s)",
    async (type) => {
      await generateImage(type, "The model old-image does not exist.");

      const error = await screen.findByRole("alert");
      expect(error).toHaveTextContent("Request failed · 404");
      expect(error).toHaveTextContent("The model old-image does not exist.");
      expect(screen.queryByRole("link", { name: "View providers" })).not.toBeInTheDocument();
    },
  );

  it.each([
    ["not_found", "no provider serves image requests; add one to the config"],
    ["not_found_error", "no format served accepts POST /v1/images/generations"],
  ])("offers configuration help for gateway 404s (%s)", async (type, message) => {
    await generateImage(type, message);

    expect(await screen.findByText("No provider serves images yet")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "View providers" })).toHaveAttribute("href", "/providers");
  });
});
