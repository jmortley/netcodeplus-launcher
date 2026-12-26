// The sidebar's UT4 group: when its list is open and when its row is lit.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import {
  foldAfterToggle,
  foldAfterView,
  foldRowClick,
  foldSavedOpen,
  foldSavedValue,
  UT4_HOME,
  UT4_PAGES,
} from "../../src/nav-fold.js";

test("the group is open until the player closes it", () => {
  assert.equal(foldSavedOpen(null), true);
  assert.equal(foldSavedOpen("something else"), true);
  assert.equal(foldSavedOpen(foldSavedValue(true)), true);
  assert.equal(foldSavedOpen(foldSavedValue(false)), false);
});

test("closing the group on one of its pages lights the row", () => {
  assert.deepEqual(foldAfterToggle(false, "servers"), { open: false, lit: true });
  assert.deepEqual(foldAfterToggle(false, "settings"), { open: false, lit: true });
  assert.deepEqual(foldAfterToggle(false, "home"), { open: false, lit: false });
  assert.deepEqual(foldAfterToggle(false, "ut99"), { open: false, lit: false });
  assert.deepEqual(foldAfterToggle(true, "servers"), { open: true, lit: false });
});

test("opening one of its pages opens the group, other pages leave it alone", () => {
  for (const page of UT4_PAGES) assert.deepEqual(foldAfterView(false, page), { open: true, lit: false });
  for (const page of ["home", UT4_HOME, "ut99", "ut2004", "launcher"]) {
    assert.deepEqual(foldAfterView(false, page), { open: false, lit: false });
    assert.deepEqual(foldAfterView(true, page), { open: true, lit: false });
  }
});

test("the row opens UT4's page, and folds the list only once that page is showing", () => {
  for (const view of ["home", "servers", "settings", "ut99", "launcher", ""]) assert.equal(foldRowClick(view), "open-page");
  assert.equal(foldRowClick(UT4_HOME), "toggle");
  // UT4's page is the row itself, not one of the pages under it.
  assert.equal(UT4_PAGES.includes(UT4_HOME), false);
  assert.deepEqual(foldAfterToggle(false, UT4_HOME), { open: false, lit: false });
});

// The list in the page and the list in the code are written twice; this keeps
// them the same, in the same order.
test("the pages under UT4 in index.html are the ones the code knows", () => {
  const html = readFileSync("index.html", "utf8");
  const from = html.indexOf('id="nav-ut4-items"');
  assert.notEqual(from, -1, "the UT4 list is in index.html");
  const list = html.slice(from, html.indexOf("</div>", from));
  const pages = [...list.matchAll(/data-nav="([a-z0-9]+)"/g)].map((m) => m[1]);
  assert.deepEqual(pages, [...UT4_PAGES]);
  // Every other page button stays outside the list.
  const outside = html.slice(0, from) + html.slice(from + list.length);
  for (const page of UT4_PAGES) assert.equal(outside.includes(`data-nav="${page}"`), false, page);
  // The row carries UT4's page, and every page a nav button names exists.
  assert.equal(html.includes(`id="nav-ut4" data-nav="${UT4_HOME}"`), true);
  for (const m of html.matchAll(/data-nav="([a-z0-9]+)"/g)) assert.equal(html.includes(`id="view-${m[1]}"`), true, m[1]);
});
