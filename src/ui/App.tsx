import React from "react";
import { Box, Text } from "ink";
import { REPL } from "./REPL.js";
import { colors } from "../utils/colors.js";

const BANNER = `
   ___ _    _____   ___ ___ ____      __  _  __
  / __) |  |_ _\\ \\  / __|_ _| __|    /  \\| |/ /
 | (__| |__ |_| \\ \\| (__ | || _|     | () | ' <
  \\___|___|___/  \\_\\___|___|___|____|\\__/|_|\\_\\
                                    |____|
`;

const KEYBOARD_SHORTCUTS = `
  Keyboard Shortcuts:
  ↑↓         Navigate history
  Ctrl+C     Quit
`;

interface AppProps {
  apiKey: string;
  model: string;
}

export function App({ apiKey, model }: AppProps) {
  return (
    <Box flexDirection="column">
      <Box marginBottom={1} paddingX={1}>
        <Text>{colors.header(BANNER)}</Text>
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
