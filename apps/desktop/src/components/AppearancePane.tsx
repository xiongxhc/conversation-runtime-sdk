import { useState } from "react";

import { chooseLook, loadLook, looks } from "../preferences/look.js";
import type { StorageLike } from "../preferences/preferences.js";
import { Pearl } from "./Pearl.js";

/** The colours, chosen by the pearl they come with. A choice shows at once and needs no saving. */
export function AppearancePane({ storage }: { storage: StorageLike }) {
  const [chosen, setChosen] = useState(() => loadLook(storage));
  return (
    <section aria-labelledby="appearance-title" className="page">
      <div className="page-column">
        <h1 id="appearance-title">Appearance</h1>
        <p className="quiet">Pick a pearl and the whole app matches it. Light or dark follows your Mac.</p>
        <fieldset className="looks">
          <legend className="visually-hidden">Pearl</legend>
          {looks.map((look) => (
            <label className="look" data-look={look.id} key={look.id}>
              <input
                checked={chosen === look.id}
                className="visually-hidden"
                name="look"
                onChange={() => {
                  setChosen(look.id);
                  chooseLook(storage, look.id);
                }}
                type="radio"
                value={look.id}
              />
              <span className="look-pearl"><Pearl size={120} /></span>
              <span className="look-name">{look.label}</span>
            </label>
          ))}
        </fieldset>
      </div>
    </section>
  );
}
