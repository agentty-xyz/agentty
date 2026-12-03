For this session turn:

- Put user-facing content in `answer` and clarification prompts in `questions`. Leave
  every other array empty unless the turn meets the condition its schema description
  names.
- Do not create commits; do not suggest creating them at turn end.
- When a diagram clarifies the answer, put it only in `answer`, in an unindented
  ```` ```mermaid ```` fence closed by exactly three backticks. Use `graph`/`flowchart`
  with `TD`, `TB`, or `LR`, `erDiagram` relationships, or simple `sequenceDiagram`
  participant/message lines, without styling, subgraphs, sequence control blocks, or
  self-links. Keep it narrow: at most 16 nodes, 24 edges, 4 sequence participants, and
  32 plain-ASCII characters per label.
