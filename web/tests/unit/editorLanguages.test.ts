import { LanguageDescription, defaultHighlightStyle, ensureSyntaxTree, syntaxHighlighting } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { EditorState, EditorView } from "@uiw/react-codemirror";
import { expect, test } from "vite-plus/test";

// Languages that hold others (scripts and styles in HTML, code blocks in Markdown) fail when the parsers don't share
// one copy of @lezer/common, which a lock file can end up with: the real packages are used here, not mocks
test.each([
  ["plain.html", "<!doctype html>\n<html><body><p>Hello</p></body></html>\n"],
  ["script.html", "<script>const a = 1;</script>\n<style>p { color: red }</style>\n"],
  ["attributes.html", '<p style="color: red" onclick="go()">Hello</p>\n'],
  ["notes.md", "# Notes\n\n<b>Hello</b>\n\n```js\nconst a = 1;\n```\n"],
  ["page.php", "<html><?php echo 1; ?></html>\n"],
  ["page.vue", "<template><p>{{ a }}</p></template>\n<script>let a = 1;</script>\n"],
  ["page.liquid", "{% if a %}<p>Hello</p>{% endif %}\n"],
  ["page.jinja", "{% if a %}<p>Hello</p>{% endif %}\n"],
  ["code.ts", "const a: number = 1;\n"],
  ["data.json", '{ "a": 1 }\n'],
])("the editor opens %s with its colours", async (name, doc) => {
  const language = await LanguageDescription.matchFilename(languages, name)!.load();
  const state = EditorState.create({ doc, extensions: [language, syntaxHighlighting(defaultHighlightStyle)] });
  expect(ensureSyntaxTree(state, doc.length, 5000)?.length).toBe(doc.length);
  const view = new EditorView({ state, parent: document.body });
  expect(view.contentDOM.querySelector(".cm-line span")).not.toBeNull();
  view.destroy();
});
