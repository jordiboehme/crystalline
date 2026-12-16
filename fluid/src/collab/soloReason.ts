/**
 * Why the editor edits alone, from the close code of the co-editing socket.
 *
 * 4400-4499 are permanent by convention: 4401 and 4403 say the access to the
 * room changed, 4404 that the document is gone. Anything else is a connection
 * that failed; the code is named so a person can report it. A refusal before
 * the upgrade (a 403 or a 404 answer) reaches the browser as 1006, because a
 * browser shows a page nothing of a refused upgrade. So after a 1006 the
 * editor reads the engram once, and `readStatus` is what that read answered:
 * 403 means the access is gone, 404 that the engram is.
 */
export function soloReason(
  closeCode: number | null,
  readStatus: number | null = null,
): string {
  if (closeCode === 1006 && readStatus === 403) {
    return "Editing solo. You no longer have access to this engram.";
  }
  if (closeCode === 1006 && readStatus === 404) {
    return "Editing solo. This engram was deleted.";
  }
  if (closeCode === 4401 || closeCode === 4403) {
    return "Editing solo. You no longer have access to live editing of this engram.";
  }
  if (closeCode === 4404) {
    return "Editing solo. This engram was deleted on the server.";
  }
  if (closeCode === null) {
    return "Editing solo. The live connection could not be opened.";
  }
  return `Editing solo. The live connection failed (close code ${String(closeCode)}).`;
}
