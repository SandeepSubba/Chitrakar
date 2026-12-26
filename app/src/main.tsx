import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import "./styles.css";
import { keepForOffline } from "./offline";
import { keepPanelFocus, watchWindowFocus } from "./windowFocus";
import { noDraftBecause, watchForEngineTraps } from "./engineGuard";
import { onePressOfHeldKeys } from "./heldKeys";
import { holdKeysWhileComposing, keepPressWhileComposing } from "./composing";

// First, so that no other listener hears a key an input method is using.
holdKeysWhileComposing();
onePressOfHeldKeys();
keepPressWhileComposing();
keepForOffline();
watchWindowFocus();
keepPanelFocus();
watchForEngineTraps();

/** Whatever goes wrong while the editor is drawn is said, with a way
 * back, rather than a white page: React takes the whole tree down with
 * an error it is not given somewhere to put (a page translator that had
 * rewritten text the editor was about to move did it). The work is in the
 * crash draft, which a reload offers back. */
class Fallen extends React.Component<{ children: React.ReactNode }, { error: string | null }> {
  state = { error: null as string | null };
  static getDerivedStateFromError(error: unknown) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
  render() {
    if (this.state.error === null) return this.props.children;
    return (
      <div role="alert" className="fallen">
        <p>The editor stopped drawing itself: {this.state.error}</p>
        <p>{noDraftBecause() ?? "Your work is kept in the recovery draft, which reloading offers back."}</p>
        <button type="button" onClick={() => location.reload()}>
          Reload
        </button>
      </div>
    );
  }
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <Fallen>
      <App />
    </Fallen>
  </React.StrictMode>,
);
