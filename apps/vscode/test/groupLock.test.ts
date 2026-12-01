import { strict as assert } from "assert";
import { test } from "node:test";

import { shouldLockGroup } from "../src/groupLock";

test("a panel alone in its active group locks it", () => {
  assert.equal(shouldLockGroup(true, 1), true);
});

test("a group that also holds the user's files is never locked", () => {
  assert.equal(shouldLockGroup(true, 2), false);
});

test("an inactive panel locks nothing, since the command acts on the active group", () => {
  assert.equal(shouldLockGroup(false, 1), false);
});
