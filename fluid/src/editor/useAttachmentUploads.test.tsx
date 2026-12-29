/**
 * Whom an upload tells that it failed when its editor has gone: the person
 * who started it, and nobody who signed in after them.
 */

import type { EditorView } from "@codemirror/view";
import { act, renderHook } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";

import { dropLateAnswers } from "../api/client";
import { clearUploadNotices, uploadNotices } from "../uploadNotices";
import { uploadAttachments } from "./attachments";
import { useAttachmentUploads } from "./useAttachmentUploads";

vi.mock("./attachments", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./attachments")>();
  return { ...actual, uploadAttachments: vi.fn(() => new Promise(() => {})) };
});

beforeEach(() => {
  clearUploadNotices();
});

it.each([
  { who: "the same account", changed: false, notices: 1 },
  { who: "another account", changed: true, notices: 0 },
])("reports a late failure for $who: $notices", ({ changed, notices }) => {
  const { result, unmount } = renderHook(() =>
    useAttachmentUploads({
      domain: "eng",
      view: () => ({}) as EditorView,
      onError: () => undefined,
      subject: "Alpha",
    }),
  );
  act(() => {
    result.current.attach([new File(["x"], "plan.png")]);
  });
  unmount();
  if (changed) dropLateAnswers();
  vi.mocked(uploadAttachments).mock.lastCall?.[0].onError("it failed");
  expect(uploadNotices()).toHaveLength(notices);
});
