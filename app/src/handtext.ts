// The words of Hand over, in English and Vietnamese. English is the default.

const en = {
  open: "Hand over",
  title: "Hand over",
  done: "Done",
  send: "Send a file",
  sendHelp: "Give one file to another PC on the same network. The other person types the code you get here. Nothing leaves your network.",
  chooseFile: "Choose a file",
  networks: "Which networks may the other PC use to reach this one?",
  noNetworks: "No network was found. Connect to one, then open this again.",
  start: "Make a code",
  receive: "Take a file",
  receiveHelp: "Paste the code from the other PC. You see the name and size and say yes or no before anything is saved.",
  codePlaceholder: "Paste the code",
  take: "Connect",
  code: "Code",
  copy: "Copy",
  copied: "Code copied.",
  timeLeft: "The code works for another {t}.",
  once: "Whoever has this code can take this file once, so send it only to the person it is for.",
  stop: "Stop",
  connecting: "Getting ready",
  waiting: "Waiting for the other PC",
  takenBy: "Taken by {from}",
  accept: "Save it",
  decline: "No",
  offerTitle: "{name} ({size}) is on offer",
  free: "Free space here: {size}",
  claims: "Its name says it is {claims}.",
  progress: "{done} of {size}",
  over: "Again",
  close: "Close",
  show: "Show in folder",
  failed: "It did not work",
  finished: "It is done",
  noFile: "No file chosen",
  check: "When it has arrived, Confluo looks inside the file and tells you if it is not what its name says. It is marked as coming from another PC, so Windows asks before running it.",
  endDone: "The other PC has the whole file, checked piece by piece.",
  endDeclined: "The other person said no.",
  endStopped: "You stopped it.",
  endExpired: "The code ran out of time before anyone took the file.",
  endStalled: "The other PC stopped answering.",
  endChanged: "The file changed while it was being sent, so it was stopped.",
  endNotWhole: "The file did not arrive whole on the other PC.",
  firewall: "Windows may ask whether to allow Confluo on your network the first time. Allow it for private networks only. The rule it makes stays until you remove it in Windows Security > Firewall.",
  minutes: "{n} min {s} s",
  seconds: "{s} s",
} as const;

const vi: Record<keyof typeof en, string> = {
  open: "Gửi file",
  title: "Gửi file giữa hai máy",
  done: "Xong",
  send: "Gửi một file",
  sendHelp: "Đưa một file cho máy khác trong cùng mạng. Người nhận gõ mã bạn nhận được ở đây. Không có gì ra khỏi mạng của bạn.",
  chooseFile: "Chọn file",
  networks: "Máy kia được dùng mạng nào để tìm đến máy này?",
  noNetworks: "Không thấy mạng nào. Hãy kết nối một mạng rồi mở lại.",
  start: "Tạo mã",
  receive: "Nhận một file",
  receiveHelp: "Dán mã từ máy kia. Bạn thấy tên và dung lượng và chọn đồng ý hoặc không trước khi có gì được lưu.",
  codePlaceholder: "Dán mã vào đây",
  take: "Kết nối",
  code: "Mã",
  copy: "Sao chép",
  copied: "Đã sao chép mã.",
  timeLeft: "Mã còn dùng được {t}.",
  once: "Ai có mã này đều lấy được file một lần, nên chỉ gửi cho đúng người cần nhận.",
  stop: "Dừng",
  connecting: "Đang chuẩn bị",
  waiting: "Đang chờ máy kia",
  takenBy: "{from} đã nhận",
  accept: "Lưu file",
  decline: "Không",
  offerTitle: "{name} ({size}) đang được gửi",
  free: "Chỗ trống ở đây: {size}",
  claims: "Theo tên thì đây là {claims}.",
  progress: "{done} trên {size}",
  over: "Làm lại",
  close: "Đóng",
  show: "Mở thư mục",
  failed: "Không thành công",
  finished: "Đã xong",
  noFile: "Chưa chọn file",
  check: "Khi file đến nơi, Confluo xem bên trong và báo nếu nó không đúng như tên gọi. File được đánh dấu là từ máy khác, nên Windows sẽ hỏi trước khi chạy.",
  endDone: "Máy kia đã có đủ file, kiểm tra từng phần một.",
  endDeclined: "Người kia đã từ chối.",
  endStopped: "Bạn đã dừng.",
  endExpired: "Mã hết hạn trước khi có ai nhận file.",
  endStalled: "Máy kia không còn trả lời.",
  endChanged: "File bị đổi trong lúc gửi nên đã dừng.",
  endNotWhole: "File đến máy kia không đầy đủ.",
  firewall: "Lần đầu, Windows có thể hỏi có cho Confluo dùng mạng không. Chỉ cho phép trên mạng riêng tư. Quy tắc đó vẫn còn cho đến khi bạn gỡ trong Windows Security > Firewall.",
  minutes: "{n} phút {s} giây",
  seconds: "{s} giây",
};

export type Key = keyof typeof en;
const words: Record<string, Record<Key, string>> = { en, vi };

export function language(): "en" | "vi" {
  return (typeof navigator !== "undefined" ? navigator.language : "en").toLowerCase().startsWith("vi") ? "vi" : "en";
}

/// One text, with {name} slots filled in.
export function t(key: Key, slots: Record<string, string | number> = {}, lang: "en" | "vi" = language()): string {
  const text = (words[lang] ?? en)[key] ?? en[key];
  return text.replace(/\{(\w+)\}/g, (_, k: string) => String(slots[k] ?? ""));
}

export const languages = ["en", "vi"] as const;
export function complete(): boolean {
  return Object.keys(en).every((k) => ((vi as Record<string, string>)[k] ?? "").length > 0);
}
