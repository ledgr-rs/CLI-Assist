import React from "react";
import { Box, Text } from "ink";
import { REPL } from "./REPL.js";
import { colors } from "../utils/colors.js";

const BANNER = "CLI-Assist";

const KEYBOARD_SHORTCUTS = "↑↓ Navigate history  |  Ctrl+C Quit";

interface AppProps {
  apiKey: string;
  model: string;
}

export function App({ apiKey, model }: AppProps) {
  return (
    <Box flexDirection="column">
      <Box borderStyle="bold" borderColor="cyan" paddingX={2} marginBottom={1}>
        <Text bold color="cyan">{BANNER}</Text>
      </Box>
      <Box paddingX={1} marginBottom={0}>
        <Text>{colors.muted("Model: ")}</Text>
        <Text>{colors.accent(model)}</Text>
      </Box>
      <Box paddingX={1} marginBottom={1}>
        <Text>{colors.muted(KEYBOARD_SHORTCUTS)}</Text>
      </Box>
      <Box paddingX={1} marginBottom={1}>
        <Text>{colors.muted("Type a message to chat. Press Enter to send.")}</Text>
      </Box>
      <REPL apiKey={apiKey} model={model} />
    </Box>
  );
}
