/**
 * A path that breaks after a slash first, and inside a name only when the
 * name alone does not fit (the caller's `wrap-anywhere`). It is copied as one
 * string.
 */

import { Fragment } from "react";
import type { ReactElement } from "react";

export function PathText({ path }: { path: string }): ReactElement {
  return (
    <>
      {path.split(/(?<=\/)/).map((part, index) => (
        <Fragment key={index}>
          {index > 0 && <wbr />}
          {part}
        </Fragment>
      ))}
    </>
  );
}
