import os
import re
import shutil
import requests

ROOT = r"C:\Users\Admin\Desktop\projects\Username Keyword Combiner Tool"

IGNORE_DIRS = {
    "venv", "__pycache__", "node_modules",
    ".git", ".idea", ".vscode"
}

OLLAMA_URL = "http://localhost:11434/api/generate"
MODEL_NAME = "llama3:8b"

TEXT_EXTENSIONS = {
    ".py", ".js", ".ts", ".jsx", ".tsx",
    ".java", ".c", ".h", ".cpp", ".hpp", ".cc", ".hh",
    ".cs", ".go", ".rs", ".swift", ".kt", ".kts",
    ".html", ".htm",
    ".css", ".scss", ".sass",
    ".sh", ".bash", ".zsh", ".fish",
    ".ps1", ".psm1", ".bat", ".cmd",
    ".make", ".mk",
    ".gradle", ".groovy",
    ".cmake",
}

EXCLUDED_EXTENSIONS = {
    ".txt", ".json", ".jsonc", ".yaml", ".yml",
    ".xml", ".md", ".rst", ".adoc",
    ".ini", ".cfg", ".toml",
    ".log", ".csv",
}


def safe_name(root, desired):
    base = desired
    counter = 1
    new_path = os.path.join(root, base)

    while os.path.exists(new_path):
        base = f"{desired} {counter}"
        new_path = os.path.join(root, base)
        counter += 1

    return base


def read_folder_contents(path):
    contents = []
    file_list = []

    for root, dirs, files in os.walk(path):
        dirs[:] = [d for d in dirs if d not in IGNORE_DIRS]
        for file in files:
            file_list.append(os.path.join(root, file))

    total = len(file_list)
    scanned = 0

    print(f"   Found {total} files to scan")

    for fpath in file_list:
        scanned += 1
        if scanned % 10 == 0 or scanned == total:
            percent = int((scanned / total) * 100)
            print(f"   Scanning files: {scanned}/{total} ({percent}%)")

        _, ext = os.path.splitext(fpath)
        ext = ext.lower()

        if ext in EXCLUDED_EXTENSIONS:
            continue

        if ext in TEXT_EXTENSIONS:
            try:
                if os.path.getsize(fpath) > 200_000:
                    continue

                with open(fpath, "r", encoding="utf-8", errors="ignore") as f:
                    contents.append(f.read())
            except:
                pass

    return "\n\n".join(contents[:10])


def ask_ollama_for_name(folder_name, folder_contents):

    def ask_once():
        prompt = f"""
You are analyzing a software project folder. Your job is to determine the
project's purpose based ONLY on the source code provided.

Your naming rules:
- The name MUST reflect what the project actually does.
- The name MUST be based on functionality, domain, and behavior.
- The name MUST be specific, not generic.
- The name MUST be 3–5 words.
- The name MUST NOT be a sentence.
- The name MUST NOT include special characters.
- The name MUST NOT include the original folder name.
- The name MUST be suitable as a folder name.

How to analyze the project:
1. Identify the main purpose of the code.
2. Identify the domain (web, CLI, automation, simulation, networking, etc.).
3. Identify the core functionality (auth system, brute forcer, renderer, parser, etc.).
4. Identify any unique behavior or patterns.
5. Use those insights to generate a meaningful name.

Examples of GOOD names:
- "Bruteforce Roblox Usernames"
- "Discord Middleman Bot"
- "Roblox Email Adder"
- "Discord Giveaway Account Bot"
- "Roblox Username Generator"

Examples of BAD names:
- "Unnamed Project Module"
- "Main Application"
- "Project Folder"
- "Core System"

Folder name: "{folder_name}"

Source code:
{folder_contents}

Respond ONLY with the final 3–5 word project name.
"""

        data = {
            "model": MODEL_NAME,
            "prompt": prompt,
            "temperature": 0.0,
            "stream": False
        }

        try:
            response = requests.post(OLLAMA_URL, json=data)

            try:
                result = response.json()
            except ValueError as e:
                print("   ❌ JSON parse error:", e)
                print("   Raw response:", response.text)
                return ""

            if "response" in result:
                return result["response"].strip()

            if "message" in result and "content" in result["message"]:
                return result["message"]["content"].strip()

            return ""

        except Exception as e:
            print(f"   ❌ Error contacting Ollama: {e}")
            return ""

    name = ask_once()

    if not name:
        print("   ⚠️ Ollama returned empty output, retrying...")
        name = ask_once()

    return name.strip()


def rename_all_directories(root):
    print(f"Scanning ONLY top-level directories in: {root}")

    for item in os.listdir(root):
        full_path = os.path.join(root, item)

        if not os.path.isdir(full_path):
            continue

        if item in IGNORE_DIRS:
            print(f"Skipping ignored directory: {item}")
            continue

        print(f"\n📁 Scanning top-level directory: {full_path}")

        contents = read_folder_contents(full_path)

        if len(contents.strip()) < 50:
            print("   ⚠️ Not enough code to analyze, skipping rename.")
            continue

        new_name = ask_ollama_for_name(item, contents)
        clean_name = re.sub(r"[^A-Za-z0-9 ]+", "", new_name).strip()

        if not clean_name:
            print("   ⚠️ Ollama failed, using fallback.")
            clean_name = "Unnamed Project Module"

        safe_new_name = safe_name(root, clean_name)
        new_path = os.path.join(root, safe_new_name)

        print(f"➡️ Renaming '{item}' → '{safe_new_name}'")

        try:
            shutil.move(full_path, new_path)
            print("   ✔ Rename successful.")
        except Exception as e:
            print(f"   ❌ Rename failed: {e}")


if __name__ == "__main__":
    rename_all_directories(ROOT)
