/**
 * The warning for a browser holding a different build than the server it is
 * talking to.
 *
 * It happens for one ordinary reason: Crystalline was upgraded while a tab
 * stayed open, and that tab is now running the old assets against the new API.
 * Nothing is blocked, because most of the surface will still work, so this is
 * a dismissible notice rather than a wall - but a symptom nobody can explain is
 * worse than a sentence naming both versions. It also offers the fix, a Reload
 * button that reloads the current page and so keeps the route.
 */

import { useState } from "react";
import { X } from "lucide-react";
import { Toast } from "radix-ui";

import { useAuth } from "../auth/AuthContext";
import { IconButton } from "./primitives";

/** The build this bundle was made from, frozen in at build time. */
const BUILD_VERSION = import.meta.env.VITE_APP_VERSION;

export function VersionSkewToast() {
  const { capabilities } = useAuth();
  const [dismissed, setDismissed] = useState(false);

  const serverVersion = capabilities.serverVersion;
  const skewed = serverVersion !== "" && serverVersion !== BUILD_VERSION;
  if (!skewed || dismissed) {
    return null;
  }

  return (
    <Toast.Provider duration={Infinity}>
      <Toast.Root
        open
        onOpenChange={(open) => {
          if (!open) {
            setDismissed(true);
          }
        }}
        className="flex flex-wrap items-start gap-3 rounded border border-amber-300 bg-amber-50 px-4 py-3 text-sm shadow-lg dark:border-amber-800 dark:bg-amber-950"
      >
        <div className="flex min-w-0 flex-1 basis-48 flex-col gap-0.5">
          <Toast.Title className="font-medium text-amber-900 dark:text-amber-100">
            Fluid {BUILD_VERSION} is talking to Crystalline {serverVersion}
          </Toast.Title>
          <Toast.Description className="text-amber-800 dark:text-amber-200">
            Reload this tab to pick up the matching build.
          </Toast.Description>
        </div>
        <Toast.Action
          altText="Reload this tab"
          onClick={() => window.location.reload()}
          className="ml-auto rounded border border-amber-400 px-2 py-0.5 font-medium text-amber-900 hover:bg-amber-100 focus-visible:ring-2 focus-visible:ring-amber-500 focus-visible:outline-none dark:border-amber-700 dark:text-amber-100 dark:hover:bg-amber-900"
        >
          Reload
        </Toast.Action>
        <Toast.Close asChild>
          <IconButton label="Dismiss" icon={X} className="-my-1 -mr-1" />
        </Toast.Close>
      </Toast.Root>
      {/* Placed by the notice corner in `App.tsx`, below the upload notices. */}
      <Toast.Viewport className="pointer-events-auto flex w-full max-w-md flex-col gap-2 outline-none" />
    </Toast.Provider>
  );
}
