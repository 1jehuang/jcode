// CarpAI VS Code Extension — connects CarpAI Server as completion backend
// Activate on Rust/TS/Python/Go files, sends inline completions via CarpAI's REST API.

const vscode = require('vscode');

function activate(context) {
  console.log('[CarpAI] Extension activated');

  // Register inline completion provider (ghost text)
  const provider = vscode.languages.registerInlineCompletionItemProvider(
    [{ scheme: 'file', language: 'rust' },
     { scheme: 'file', language: 'typescript' },
     { scheme: 'file', language: 'python' },
     { scheme: 'file', language: 'go' },
     { scheme: 'file', language: 'javascript' }],
    {
      async provideInlineCompletionItems(document, position) {
        const config = vscode.workspace.getConfiguration('carpai');
        if (!config.get('enabled')) return;

        const serverUrl = config.get('serverUrl');
        const model = config.get('model');
        const before = document.getText(new vscode.Range(new vscode.Position(0, 0), position));
        const after = document.getText(new vscode.Range(position, document.lineAt(document.lineCount - 1).range.end));

        try {
          const resp = await fetch(`${serverUrl}/v1/completions`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              model,
              prompt: before,
              suffix: after,
              max_tokens: 64,
              temperature: 0.3,
              stream: false,
            }),
          });
          if (!resp.ok) return;

          const data = await resp.json();
          const text = data.choices?.[0]?.text;
          if (!text) return;

          return [new vscode.InlineCompletionItem(text)];
        } catch (e) {
          // Server not available — silently skip
          return;
        }
      }
    }
  );

  context.subscriptions.push(provider);
  console.log('[CarpAI] Inline completion provider registered');
}

function deactivate() {}

module.exports = { activate, deactivate };
