// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

// Offline Win32 transport test. The child stands in for the chosen SSH
// executable, checks its inherited environment, and echoes raw input.
#include "session.c"

static const char keys[] = "\xe6\xb0\xb4\x1b\x7f\x03\x1b[A\r";
static const char diagnostic[] = "prompt\nnext\r\n";
static const char normalized[] = "prompt\r\nnext\r\n";

static int child(int argc, char **argv) {
  BOOL ssh = !strcmp(argv[0], "ssh.exe");
  if (argc != (ssh ? 7 : 6) || strcmp(argv[argc - 1], "user@host") ||
      strcmp(argv[argc - 2], "2222") ||
      strcmp(argv[argc - 3], ssh ? "-p" : "-P") ||
      strcmp(argv[1], ssh ? "-tt" : "-ssh") ||
      strcmp(argv[2], ssh ? "-e" : "-t") || (ssh && strcmp(argv[3], "none")))
    return 1;
  char term[64];
  if (!GetEnvironmentVariableA("TERM", term, sizeof(term)) ||
      strcmp(term, "xterm-256color"))
    return 2;
  DWORD n;
  if (!WriteFile(GetStdHandle(STD_ERROR_HANDLE), diagnostic,
                 sizeof(diagnostic) - 1, &n, NULL))
    return 3;
  char buf[sizeof(keys)];
  if (!ReadFile(GetStdHandle(STD_INPUT_HANDLE), buf, sizeof(buf), &n, NULL) ||
      n != sizeof(keys) - 1 || memcmp(buf, keys, n))
    return 4;
  const char response[] = "\x1b[1mOK\n";
  return !WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), response,
                    sizeof(response) - 1, &n, NULL);
}

static int receive(Session *s, const char *expected) {
  char buf[8];
  DWORD start = GetTickCount();
  while (*expected && GetTickCount() - start < 5000) {
    int n = sv_read(s, buf, sizeof(buf));
    if (n < 0 || (size_t)n > strlen(expected) || memcmp(expected, buf, n))
      return 0;
    expected += n;
    if (!n)
      Sleep(2);
  }
  return *expected == 0;
}

int main(int argc, char **argv) {
  if (argc > 1)
    return child(argc, argv);
  wchar_t exe[MAX_PATH];
  DWORD len = GetModuleFileNameW(NULL, exe, MAX_PATH);
  if (!len || len >= MAX_PATH)
    return 5;
  SetEnvironmentVariableW(L"TERM", L"local");
  for (int kind = 1; kind <= 2; kind++) {
    SetEnvironmentVariableW(kind == 1 ? L"SILVER_SSH_EXE" : L"SILVER_PLINK_EXE",
                            exe);
    if (sv_remote(80, 25, kind, "-v", 22) ||
        sv_remote(80, 25, kind, "host extra", 22))
      return 6;
    Session *s = sv_remote(80, 25, kind, "user@host", 2222);
    if (!s)
      return 7;
    int ok = receive(s, normalized) &&
             sv_write(s, keys, sizeof(keys) - 1) == sizeof(keys) - 1 &&
             receive(s, "\x1b[1mOK\n");
    sv_end(s);
    if (!ok)
      return 8;
  }
  char original[32];
  if (!GetEnvironmentVariableA("TERM", original, sizeof(original)) ||
      strcmp(original, "local"))
    return 9;
  puts("Win32 client argv, TERM, diagnostic and raw pipes passed");
  return 0;
}
