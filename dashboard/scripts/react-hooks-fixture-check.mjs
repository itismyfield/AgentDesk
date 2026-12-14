import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { analyze, baselineErrors, check, counts } from "./react-hooks-gate.mjs";

function fixture(source) {
  const dir = mkdtempSync(join(tmpdir(), "adk-hooks-"));
  try {
    writeFileSync(join(dir, "Fixture.tsx"), source);
    return analyze(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("missing reactive dependencies fail but parent dependencies and stable setters pass", () => {
  const source = `import { useEffect as effect, useState } from 'react';
    export function Fixture(props: { user: { name: string } }) {
      const [value, setValue] = useState('');
      effect(() => { setValue(props.user.name); }, []);
      return <p>{value}</p>;
    }`;
  const findings = check(fixture(source), {});
  assert.deepEqual(findings.map(({rule, detail}) => [rule, detail]), [["exhaustive-deps", "props.user.name"]]);
  assert.deepEqual(check(fixture(source.replace("}, []);", "}, [props.user]);")), {}), []);
});

test("a called member requires its receiver, including wrapped and optional calls", () => {
  for (const call of [
    "tasks.filter(Boolean)",
    "(tasks.filter)(Boolean)",
    "(tasks.filter!)(Boolean)",
    "(tasks.filter as typeof tasks.filter)(Boolean)",
    "(tasks['filter'] satisfies typeof tasks.filter)(Boolean)",
    "(tasks.filter<number>)(Boolean)",
    "tasks?.filter?.(Boolean)",
  ]) {
    const source = (dependency) => `import { useMemo } from 'react';
      export function Fixture({ tasks }: { tasks: number[] }) {
        return useMemo(() => ${call}, [${dependency}]);
      }`;
    assert.deepEqual(fixture(source("tasks.filter")).map(({rule, detail}) => [rule, detail]),
      [["exhaustive-deps", "tasks"]], call);
    assert.deepEqual(fixture(source("tasks")), [], call);
  }
});

test("nested method calls retain the receiver path without shortening an uncalled member", () => {
  const source = (dependencies) => `import { useMemo } from 'react';
    export function Fixture({ aggregation, inScope }: {
      aggregation: { segments: number[] }; inScope: Set<number>;
    }) {
      return useMemo(() => [
        (aggregation!.segments).some(Boolean), inScope.has(1), aggregation.segments.filter,
      ], [${dependencies}]);
    }`;
  assert.deepEqual(fixture(source("")).map(({detail}) => detail),
    ["aggregation.segments", "inScope", "aggregation.segments.filter"]);
  assert.deepEqual(fixture(source("aggregation.segments, inScope")), []);
});

test("ordinary hooks after an early exit or inside a loop fail; React use inside a branch passes", () => {
  const findings = fixture(`import * as R from 'react';
    export function Fixture({ show }: { show: boolean }) {
      if (show) R.use(Promise.resolve(7));
      if (!show) return null;
      R.useEffect(() => {}, []);
      for (let i = 0; i < 2; i++) R.useState(i);
      return null;
    }`);
  assert.deepEqual(findings.map(({rule, name}) => [rule, name]),
    [["rules-of-hooks", "useEffect"], ["rules-of-hooks", "useState"]]);
});

test("existing debt allows only its locked occurrence count", () => {
  const findings = fixture(`import { useEffect } from 'react';
    function Fixture({ value }: { value: string }) {
      useEffect(() => console.log(value), []);
    }`);
  assert.equal(findings.length, 1);
  assert.equal(check(findings, counts(findings)).length, 0);
  assert.equal(check([...findings, ...findings], counts(findings)).length, 1);
});

test("memoization without a dependency list and hiding new debt both fail", () => {
  const findings = fixture(`import { useMemo } from "react";
    function Fixture({ value }: { value: string }) {
      return useMemo(() => value.trim());
    }`);
  assert.deepEqual(check(findings, {}).map(({rule, detail}) => [rule, detail]),
    [["exhaustive-deps", "dependency list is missing"]]);
  const baseline = counts(findings);
  assert.equal(baselineErrors(baseline, baseline, {}).length, 1);
  assert.equal(baselineErrors(baseline, {}, baseline).length, 1);
  assert.deepEqual(baselineErrors(baseline, baseline, baseline), []);
});
