import { createRoot } from "react-dom/client";

import { App } from "./App.js";
import { loadLook, showLook } from "./preferences/look.js";
import "./styles.css";

const rootElement = document.getElementById("root");
if (!rootElement) throw new Error("Desktop root element is missing");

showLook(loadLook(window.localStorage));
createRoot(rootElement).render(<App />);
