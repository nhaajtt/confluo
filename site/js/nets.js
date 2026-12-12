// The three networks of the page. Whatever is cut or changed here changes the river everywhere.
import { onLang } from "./lang.js";

export const nets = [
  { id: "ethernet", name: { en: "Ethernet", vi: "Dây LAN" }, speed: 400, on: true, flow: 400 },
  { id: "wifi", name: { en: "Wi-Fi", vi: "Wi-Fi" }, speed: 180, on: true, flow: 180 },
  { id: "phone", name: { en: "Phone", vi: "Điện thoại" }, speed: 80, on: true, flow: 80 },
];

const heard = [];
export const changed = (run) => heard.push(run);
const tell = () => { for (const run of heard) run(); };

// Cuts a network off, or lets it back in. The last one running stays.
export function cut(i) {
  const net = nets[i];
  if (net.on && !nets.some((other) => other !== net && other.on && other.speed)) return false;
  net.on = !net.on;
  tell();
  return true;
}

export function setSpeed(i, speed) {
  nets[i].speed = speed;
  nets[i].on = true;
  tell();
}

onLang(tell);
