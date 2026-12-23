import { CallClient } from "@conversation/runtime/call";

const callButton = document.querySelector("#call");
const muteButton = document.querySelector("#mute");
const state = document.querySelector("#state");
const log = document.querySelector("#log");

let call;
let draft;
let answer;

function line(kind) {
  const paragraph = document.createElement("p");
  paragraph.className = kind;
  log.append(paragraph);
  return paragraph;
}

function idle(message) {
  call = undefined;
  draft = undefined;
  callButton.textContent = "Call";
  callButton.disabled = false;
  muteButton.disabled = true;
  muteButton.textContent = "Mute";
  state.textContent = message;
}

callButton.addEventListener("click", async () => {
  if (call) {
    callButton.disabled = true;
    call.end();
    return;
  }
  callButton.disabled = true;
  state.textContent = "Calling";
  try {
    const response = await fetch("/call", { method: "POST" });
    if (!response.ok) throw new Error("the call could not be created");
    call = new CallClient({
      ...(await response.json()),
      onState: (name) => (state.textContent = name),
      onTranscript: (text, final) => {
        draft ??= line("you draft");
        draft.textContent = text;
        if (final) {
          draft.className = "you";
          draft = undefined;
        }
      },
      onAnswer: (turn, delta) => {
        if (answer?.turn !== turn) answer = { turn, line: line("agent") };
        answer.line.textContent += delta;
      },
      onAnswerEnd: (turn, outcome) => {
        if (answer?.turn === turn) answer.line.classList.add(outcome);
      },
      onProblem: (code) => (line("problem").textContent = `Something failed: ${code}`),
      onEnded: (reason) => idle(`Call ended: ${reason}`),
    });
    await call.start();
    callButton.textContent = "Hang up";
    callButton.disabled = false;
    muteButton.disabled = false;
  } catch (error) {
    idle(error.message);
  }
});

muteButton.addEventListener("click", () => {
  call.setMuted(!call.isMuted);
  muteButton.textContent = call.isMuted ? "Unmute" : "Mute";
});
