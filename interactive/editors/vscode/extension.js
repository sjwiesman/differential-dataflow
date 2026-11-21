// Starts ddp-lsp for .ddp files. The binary is `ddp.server.path`, else ~/.cargo/bin/ddp-lsp
// (where `cargo install` puts it, and often missing from PATH when VS Code starts from the Dock),
// else `ddp-lsp` on PATH.

const fs = require("fs");
const os = require("os");
const path = require("path");
const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

function serverPath() {
  const configured = vscode.workspace.getConfiguration("ddp").get("server.path");
  if (configured) {
    return configured.replace(/^~(?=$|\/)/, os.homedir());
  }
  const cargo = path.join(os.homedir(), ".cargo", "bin", "ddp-lsp");
  return fs.existsSync(cargo) ? cargo : "ddp-lsp";
}

async function start() {
  const command = serverPath();
  client = new LanguageClient(
    "ddp",
    "DDP language server",
    { command },
    { documentSelector: [{ language: "ddp" }] },
  );
  try {
    await client.start();
  } catch (e) {
    vscode.window.showErrorMessage(
      `Could not start ${command}: ${e.message}. Install it with ` +
        "`cargo install --path interactive/lsp`, or set ddp.server.path.",
    );
  }
}

async function activate(context) {
  await start();
  context.subscriptions.push(
    vscode.commands.registerCommand("ddp.restartServer", async () => {
      await client?.stop();
      await start();
    }),
  );
}

async function deactivate() {
  await client?.stop();
}

module.exports = { activate, deactivate };
