// Run with: node --test tests/js/
import { describe, test } from "node:test";
import assert from "node:assert/strict";
import { buildArgs, commandLine, shellQuote, splitUrls } from "../../assets/gui/args.js";

describe("buildArgs", () => {
  test("fields left at grab-site's defaults add no options", () => {
    const { options, urls } = buildArgs({
      urls: " https://e.com/\n\nhttps://f.com/ https://g.com/ ",
      concurrency: "2",
      delay: "0",
      level: "inf",
      pageRequisitesLevel: "5",
      maxContentLength: "-1",
      warcMaxSize: "5368709120",
      dir: " ",
      igsets: [],
    });
    assert.deepEqual(options, []);
    assert.deepEqual(urls, ["https://e.com/", "https://f.com/", "https://g.com/"]);
  });

  test("changed fields and checked boxes become --name=value options and flags", () => {
    const { options } = buildArgs({
      concurrency: "4",
      delay: "100-200",
      maxContentLength: "1000",
      ua: "My Bot/1.0",
      igsets: ["forums", "blogs"],
      one: true,
      noVideo: true,
      debug: false,
    });
    assert.deepEqual(options, [
      "--concurrency=4",
      "--delay=100-200",
      "--max-content-length=1000",
      "--ua=My Bot/1.0",
      "--igsets=forums,blogs",
      "--1",
      "--no-video",
    ]);
  });
});

describe("commandLine", () => {
  test("quotes words that need it and puts extra options before the URLs", () => {
    assert.equal(
      commandLine(["--ua=a b", "--1"], ["https://e.com/?a=1&b=2"], " --igon "),
      "grab-site '--ua=a b' --1 --igon 'https://e.com/?a=1&b=2'",
    );
    assert.equal(commandLine([], ["-x"]), "grab-site -- -x");
    assert.equal(shellQuote("it's"), `'it'\\''s'`);
    assert.deepEqual(splitUrls(undefined), []);
  });
});
