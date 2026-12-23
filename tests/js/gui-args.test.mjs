// Run with: node --test tests/js/
import { describe, test } from "node:test";
import assert from "node:assert/strict";
import { buildArgs, commandLine, iaArgs, shellQuote, splitIgsetUrls, splitUrls, uploadArgs } from "../../assets/gui/args.js";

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

describe("own ignores", () => {
  test("each line is an --ignore; blank lines and comments are left out", () => {
    const { options, urls } = buildArgs({
      noGlobalIgset: true,
      ignores: "/calendar/\r\n\n  # note\n\\?sort=a,b\n",
      urls: "https://e.com/",
    });
    assert.deepEqual(options, ["--ignore=/calendar/", "--ignore=\\?sort=a,b", "--no-global-igset"]);
    assert.equal(
      commandLine(options, urls),
      "grab-site --ignore=/calendar/ '--ignore=\\?sort=a,b' --no-global-igset https://e.com/",
    );
  });
});

describe("ignore sets from URLs", () => {
  test("are added to the checked ones, however they are separated", () => {
    const { options } = buildArgs({
      igsets: ["forums"],
      igsetUrls: "https://e.com/a.txt\n https://e.com/b.txt, http://f.com/c,d.txt,https://g.com/ ",
    });
    assert.deepEqual(options, [
      "--igsets=forums,https://e.com/a.txt,https://e.com/b.txt,http://f.com/c%2Cd.txt,https://g.com/",
    ]);
    assert.deepEqual(splitIgsetUrls(undefined), []);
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

describe("iaArgs", () => {
  test("empty settings give no options; filled ones give --ia-* options", () => {
    assert.deepEqual(iaArgs({}), []);
    assert.deepEqual(iaArgs({ warc: true, meta: true, cdx: true, derive: true, item: " " }), []);
    assert.deepEqual(
      iaArgs({
        item: "crawl-{domain}",
        collections: "a, b  c",
        title: "T",
        subjects: "one, two ,",
        warc: true,
        meta: false,
        cdx: true,
        derive: false,
        deleteAfterUpload: true,
      }),
      [
        "--ia-item=crawl-{domain}",
        "--ia-collection=a",
        "--ia-collection=b",
        "--ia-collection=c",
        "--ia-title=T",
        "--ia-subject=one",
        "--ia-subject=two",
        "--ia-files=warc,cdx",
        "--no-ia-derive",
        "--ia-delete-after-upload",
      ],
    );
  });

  test("buildArgs adds them only with Upload to archive.org checked", () => {
    const ia = { item: "x", atEnd: true };
    assert.deepEqual(buildArgs({ ia }).options, []);
    assert.deepEqual(buildArgs({ uploadToIa: true, ia }).options, [
      "--upload-to-ia",
      "--ia-item=x",
      "--ia-upload-at-end",
    ]);
  });
});

describe("uploadArgs", () => {
  test("Upload and delete adds --ia-delete-after-upload once", () => {
    assert.deepEqual(uploadArgs({ item: "x" }), ["--ia-item=x"]);
    assert.deepEqual(uploadArgs({ item: "x" }, true), ["--ia-item=x", "--ia-delete-after-upload"]);
    assert.deepEqual(uploadArgs({ deleteAfterUpload: true }, true), ["--ia-delete-after-upload"]);
  });
});
