import "@astryxdesign/core/reset.css";
import "@astryxdesign/core/astryx.css";
import "./styles/blueprint.css";

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App.jsx";

createRoot(document.getElementById("root")).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
