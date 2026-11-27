"use client";

import { useState } from "react";
import { ChevronDown, RotateCcw } from "lucide-react";

// The animation of a group of transaction cards is CSS only: it runs while the cards are inside
// an element with the class `tx-play`. The server sets `play` for a step that just finished.
// The page reloads its data every two seconds around this component, which keeps the same
// element, so the animation runs once. "Replay" mounts a new element, which runs it again.
export function Playback({ play, children }) {
  const [turn, again] = useState(0);
  return (
    <div className="tx-playback">
      <button type="button" className="refresh tx-replay" onClick={() => again(turn + 1)}>
        <RotateCcw size={13} />
        Replay
      </button>
      <div key={turn} className={play || turn > 0 ? "tx-play" : undefined}>
        {children}
      </div>
    </div>
  );
}

// An earlier step, collapsed. Opening it plays its cards.
export function PastStep({ summary, children }) {
  const [opened, count] = useState(0);
  return (
    <details className="tx-past" onToggle={(event) => event.currentTarget.open && count((times) => times + 1)}>
      <summary>
        <ChevronDown size={15} />
        {summary}
      </summary>
      <div key={opened} className={opened ? "tx-play" : undefined}>
        {children}
      </div>
    </details>
  );
}
