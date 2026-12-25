import { close, end, heading, questions } from "./secretaryAnswers.json";

const start = `\n\n${heading}\n`;
const unanswered = questions.map(() => "");

function render(answers: string[]) {
  const lines = questions.map(([open], index) => answers[index].trim() && `${open}${answers[index]}${close}\n`).join("");
  return lines && `${start}${lines}${end}`;
}

export function readSecretaryAnswers(prompt: string) {
  const from = prompt.indexOf(start);
  if (from < 0) return prompt.includes(heading) ? null : { from: prompt.length, to: prompt.length, answers: unanswered };
  const to = prompt.indexOf(end, from) + end.length;
  const section = prompt.slice(from, to);
  const answers = questions.map(([open]) => section.split("\n")
    .find((line) => line.startsWith(open) && line.endsWith(close))?.slice(open.length, -close.length) ?? "");
  return section && render(answers) === section && !prompt.includes(heading, to) ? { from, to, answers } : null;
}

export function writeSecretaryAnswers(prompt: string, answers = unanswered) {
  const saved = readSecretaryAnswers(prompt);
  return saved ? prompt.slice(0, saved.from) + render(answers) + prompt.slice(saved.to) : prompt;
}
