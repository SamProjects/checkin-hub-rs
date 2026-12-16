import React from "react";
import ReactDOM from "react-dom/client";
import "./styles.css";
import { applyTheme } from "./api";
import App from "./App";

applyTheme(localStorage.getItem("checkin_theme") || "system");

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
