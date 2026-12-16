import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { App } from "./App";
import { lang } from "./i18n";
import "./index.css";

document.documentElement.lang = lang;

const root = document.getElementById("root");
if (!root) throw new Error("missing #root element");

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
