// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

// The frontend owns VT state. This translation unit only transports bytes.
#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#define API __declspec(dllexport)
typedef struct {
  HANDLE child, input, output, diagnostics, job;
  BOOL prefer_stdout;
  unsigned char previous;
} Session;

static void release(HANDLE h) {
  if (h && h != INVALID_HANDLE_VALUE)
    CloseHandle(h);
}
API void sv_end(Session *s) {
  if (!s)
    return;
  release(s->input);
  release(s->output);
  release(s->diagnostics);
  // An owned job also closes descendants which inherited the pipes.
  if (s->child && WaitForSingleObject(s->child, 50) == WAIT_TIMEOUT)
    TerminateProcess(s->child, 1);
  release(s->job);
  release(s->child);
  free(s);
}
// Search explicit absolute directories only. In particular, opening a
// document in an untrusted directory must not select an adjacent ssh.exe.
static BOOL absolute(const wchar_t *path) {
  return ((path[0] >= L'A' && path[0] <= L'Z') ||
          (path[0] >= L'a' && path[0] <= L'z')) &&
         path[1] == L':' && (path[2] == L'\\' || path[2] == L'/');
}
static BOOL client_path(int kind, wchar_t *exe) {
  const wchar_t *name = kind == 1 ? L"ssh.exe" : L"plink.exe";
  DWORD n = GetEnvironmentVariableW(
      kind == 1 ? L"SILVER_SSH_EXE" : L"SILVER_PLINK_EXE", exe, MAX_PATH);
  if (n)
    return n < MAX_PATH && absolute(exe);
  wchar_t base[MAX_PATH];
  n = kind == 1 ? GetSystemDirectoryW(base, MAX_PATH)
                : GetEnvironmentVariableW(L"ProgramFiles", base, MAX_PATH);
  if (n && n < MAX_PATH - 10 && absolute(base)) {
    wcscat(base, kind == 1 ? L"\\OpenSSH" : L"\\PuTTY");
    n = SearchPathW(base, name, NULL, MAX_PATH, exe, NULL);
    if (n && n < MAX_PATH)
      return TRUE;
  }
  DWORD size = GetEnvironmentVariableW(L"PATH", NULL, 0);
  if (!size || size > 32768)
    return FALSE;
  wchar_t *path = calloc(size, sizeof(wchar_t));
  if (!path)
    return FALSE;
  BOOL found = FALSE;
  n = GetEnvironmentVariableW(L"PATH", path, size);
  if (n && n < size) {
    for (wchar_t *dir = path, *next; dir; dir = next) {
      next = wcschr(dir, L';');
      if (next)
        *next++ = 0;
      if (!absolute(dir))
        continue;
      n = SearchPathW(dir, name, NULL, MAX_PATH, exe, NULL);
      if (n && n < MAX_PATH) {
        found = TRUE;
        break;
      }
    }
  }
  free(path);
  return found;
}

// Win32-OpenSSH otherwise advertises "dumb" when its input is a pipe.
// Supply a sorted child-only block without changing the GUI process.
static wchar_t *terminal_environment(void) {
  static const wchar_t term[] = L"TERM=xterm-256color";
  wchar_t *original = GetEnvironmentStringsW();
  if (!original)
    return NULL;
  const wchar_t *end = original;
  while (*end)
    end += wcslen(end) + 1;
  wchar_t *result =
      calloc(end - original + ARRAYSIZE(term) + 1, sizeof(wchar_t));
  if (result) {
    wchar_t *out = result;
    BOOL added = FALSE;
    for (const wchar_t *p = original; p < end; p += wcslen(p) + 1) {
      if (!_wcsnicmp(p, L"TERM=", 5))
        continue;
      if (!added && _wcsicmp(p, term) > 0) {
        memcpy(out, term, sizeof(term));
        out += ARRAYSIZE(term);
        added = TRUE;
      }
      size_t count = wcslen(p) + 1;
      memcpy(out, p, count * sizeof(*p));
      out += count;
    }
    if (!added)
      memcpy(out, term, sizeof(term));
  }
  FreeEnvironmentStringsW(original);
  return result;
}

static Session *spawn(int cols, int rows, int kind, const char *target,
                      int port) {
  (void)cols;
  (void)rows;
  Session *s = calloc(1, sizeof(*s));
  if (!s)
    return NULL;
  SECURITY_ATTRIBUTES inherit = {sizeof(inherit), NULL, TRUE};
  HANDLE in = NULL, out = NULL, err = NULL;
  wchar_t shell[MAX_PATH], pipe[128], cmd[768] = L"cmd.exe /D /Q";
  PROCESS_INFORMATION process = {0};
  STARTUPINFOEXW si = {0};
  SIZE_T bytes = 0;
  BOOL initialized = FALSE;
  wchar_t *environment = NULL;
  if (kind) {
    wchar_t dest[513], option[32] = L"";
    if (!client_path(kind, shell) ||
        !MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, target, -1, dest,
                             513))
      goto fail;
    if (port)
      swprintf(option, 32, kind == 1 ? L"-p %d " : L"-P %d ", port);
    // No command interpreter. The frontend accepts a single host operand.
    if (swprintf(cmd, 768, L"%ls %ls%ls",
                 kind == 1 ? L"ssh.exe -tt -e none" : L"plink.exe -ssh -t",
                 option, dest) < 0)
      goto fail;
  } else {
    UINT n = GetSystemDirectoryW(shell, MAX_PATH);
    if (!n || n > MAX_PATH - 10)
      goto fail;
    wcscat(shell, L"\\cmd.exe");
  }
  // The writer must never block the UI on a full stdin pipe.
  swprintf(pipe, 128, L"\\\\.\\pipe\\silver-%lu-%p", GetCurrentProcessId(),
           (void *)s);
  s->input = CreateNamedPipeW(
      pipe, PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
      PIPE_TYPE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 65536, 0, 0,
      NULL);
  if (s->input == INVALID_HANDLE_VALUE)
    goto fail;
  in = CreateFileW(pipe, GENERIC_READ, 0, &inherit, OPEN_EXISTING, 0, NULL);
  if (in == INVALID_HANDLE_VALUE ||
      !CreatePipe(&s->output, &out, &inherit, 65536) ||
      !SetHandleInformation(s->output, HANDLE_FLAG_INHERIT, 0))
    goto fail;
  if (kind && (!CreatePipe(&s->diagnostics, &err, &inherit, 65536) ||
               !SetHandleInformation(s->diagnostics, HANDLE_FLAG_INHERIT, 0)))
    goto fail;
  HANDLE allowed[] = {in, out, err};
  InitializeProcThreadAttributeList(NULL, 1, 0, &bytes);
  si.lpAttributeList = malloc(bytes);
  if (!si.lpAttributeList ||
      !InitializeProcThreadAttributeList(si.lpAttributeList, 1, 0, &bytes))
    goto fail;
  initialized = TRUE;
  if (!UpdateProcThreadAttribute(si.lpAttributeList, 0,
                                 PROC_THREAD_ATTRIBUTE_HANDLE_LIST, allowed,
                                 (err ? 3 : 2) * sizeof(HANDLE), NULL, NULL))
    goto fail;
  si.StartupInfo.cb = sizeof(si);
  si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
  si.StartupInfo.hStdInput = in;
  si.StartupInfo.hStdOutput = out;
  si.StartupInfo.hStdError = err ? err : out;
  s->job = CreateJobObjectW(NULL, NULL);
  JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {0};
  limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
  if (!s->job ||
      !SetInformationJobObject(s->job, JobObjectExtendedLimitInformation,
                               &limits, sizeof(limits)))
    goto fail;
  // A hidden console still exposes CONIN$ and CONOUT$. Detach remote
  // clients so Plink can use its redirected handles for login prompts.
  DWORD console = kind ? DETACHED_PROCESS : CREATE_NO_WINDOW;
  if (kind && !(environment = terminal_environment()))
    goto fail;
  if (!CreateProcessW(shell, cmd, NULL, NULL, TRUE,
                      EXTENDED_STARTUPINFO_PRESENT | console |
                          CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
                      environment, NULL, &si.StartupInfo, &process))
    goto fail;
  s->child = process.hProcess;
  if (!AssignProcessToJobObject(s->job, s->child) ||
      ResumeThread(process.hThread) == (DWORD)-1)
    goto fail;
  release(process.hThread);
  release(in);
  release(out);
  release(err);
  free(environment);
  DeleteProcThreadAttributeList(si.lpAttributeList);
  free(si.lpAttributeList);
  return s;
fail:
  fprintf(stderr, "Silver pipes failed: %lu\n", GetLastError());
  release(process.hThread);
  release(in);
  release(out);
  release(err);
  free(environment);
  if (initialized)
    DeleteProcThreadAttributeList(si.lpAttributeList);
  free(si.lpAttributeList);
  sv_end(s);
  return NULL;
}
static int read_pipe(HANDLE pipe, void *dst, DWORD size) {
  DWORD avail, got;
  if (!pipe)
    return -1;
  if (!PeekNamedPipe(pipe, NULL, 0, NULL, &avail, NULL))
    return GetLastError() == ERROR_BROKEN_PIPE ? -1 : -2;
  if (!avail)
    return 0;
  return ReadFile(pipe, dst, avail < size ? avail : size, &got, NULL) ? (int)got
                                                                      : -2;
}

API int sv_read(Session *s, void *dst, uint32_t size) {
  // Plink's host-key prompts use bare LF on stderr. Normalize only
  // diagnostics, leaving the remote PTY byte stream untouched.
  if (size < 2)
    return -2;
  BOOL alive = WaitForSingleObject(s->child, 0) == WAIT_TIMEOUT;
  BOOL open = FALSE;
  for (int pass = 0; pass < 2; pass++) {
    BOOL output = pass ? !s->prefer_stdout : s->prefer_stdout;
    unsigned char *buf = dst;
    DWORD room = output ? size : size / 2;
    int n = read_pipe(output ? s->output : s->diagnostics,
                      output ? buf : buf + room, room);
    if (n == -2)
      return -2;
    if (n <= 0) {
      open |= n == 0;
      continue;
    }
    s->prefer_stdout = !output;
    if (output)
      return n;
    int used = 0;
    for (int i = 0; i < n; i++) {
      unsigned char ch = buf[room + i];
      if (ch == '\n' && s->previous != '\r')
        buf[used++] = '\r';
      buf[used++] = ch;
      s->previous = ch;
    }
    return used;
  }
  return alive && open ? 0 : -1;
}
API int sv_write(Session *s, const void *src, uint32_t size) {
  DWORD sent;
  return WriteFile(s->input, src, size, &sent, NULL) ? (int)sent : -2;
}
API int sv_resize(Session *s, int cols, int rows) {
  (void)s;
  (void)cols;
  (void)rows;
  return 0; // A byte pipe has no terminal dimensions.
}
#else
#define API
#include <errno.h>
#include <fcntl.h>
#include <pty.h>
#include <signal.h>
#include <sys/wait.h>
#include <unistd.h>
typedef struct {
  pid_t child;
  int fd;
} Session;
void sv_end(Session *s) {
  if (!s)
    return;
  close(s->fd);
  if (s->child > 0) {
    kill(s->child, SIGHUP);
    for (int i = 0; i < 20; i++) {
      int rc = waitpid(s->child, NULL, WNOHANG);
      if (rc > 0 || (rc < 0 && errno == ECHILD)) {
        free(s);
        return;
      }
      usleep(2500);
    }
    kill(s->child, SIGKILL);
    while (waitpid(s->child, NULL, 0) < 0 && errno == EINTR) {
    }
  }
  free(s);
}
extern char **environ;
static Session *spawn(int cols, int rows, int kind, const char *target,
                      int port) {
  Session *s = calloc(1, sizeof(*s));
  if (!s)
    return NULL;
  struct winsize ws = {.ws_col = cols, .ws_row = rows};
  const char *shell = getenv("SHELL");
  if (!shell || shell[0] != '/')
    shell = "/bin/sh";
  char service[12];
  snprintf(service, sizeof(service), "%d", port);
  char *args[9] = {(char *)shell, "-i", NULL};
  if (kind) {
    int k = 0;
    args[k++] = kind == 1 ? "ssh" : "plink";
    args[k++] = kind == 1 ? "-tt" : "-ssh";
    if (kind == 1) {
      args[k++] = "-e";
      args[k++] = "none";
    } else {
      args[k++] = "-t";
    }
    if (port) {
      args[k++] = kind == 1 ? "-p" : "-P";
      args[k++] = service;
    }
    args[k++] = (char *)target;
    args[k] = NULL;
  }
  size_t n = 0;
  while (environ[n])
    n++;
  char **env = calloc(n + 3, sizeof(char *));
  if (!env) {
    free(s);
    return NULL;
  }
  size_t j = 0;
  for (size_t i = 0; i < n; i++)
    if (strncmp(environ[i], "TERM=", 5) &&
        strncmp(environ[i], "COLORTERM=", 10))
      env[j++] = environ[i];
  env[j++] = "TERM=xterm-256color";
  env[j] = "COLORTERM=truecolor";
  s->child = forkpty(&s->fd, NULL, NULL, &ws);
  if (!s->child) {
    if (kind)
      execvpe(args[0], args, env);
    else
      execve(shell, args, env);
    _exit(127);
  }
  free(env);
  if (s->child < 0) {
    free(s);
    return NULL;
  }
  if (fcntl(s->fd, F_SETFL, O_NONBLOCK) < 0 ||
      fcntl(s->fd, F_SETFD, FD_CLOEXEC) < 0) {
    sv_end(s);
    return NULL;
  }
  return s;
}
int sv_read(Session *s, void *dst, uint32_t size) {
  ssize_t n = read(s->fd, dst, size);
  if (n > 0)
    return (int)n;
  if (!n || errno == EIO)
    return -1;
  return errno == EINTR || errno == EAGAIN ? 0 : -2;
}
int sv_write(Session *s, const void *src, uint32_t size) {
  ssize_t n = write(s->fd, src, size);
  if (n >= 0)
    return (int)n;
  return errno == EINTR || errno == EAGAIN ? 0 : -2;
}
int sv_resize(Session *s, int cols, int rows) {
  struct winsize ws = {.ws_col = cols, .ws_row = rows};
  return ioctl(s->fd, TIOCSWINSZ, &ws) == 0 ? 1 : -1;
}
#endif

API Session *sv_start(int cols, int rows) {
  return spawn(cols, rows, 0, NULL, 0);
}

API Session *sv_remote(int cols, int rows, int kind, const char *target,
                       int port) {
  if ((kind != 1 && kind != 2) || !target || !target[0] || target[0] == '-' ||
      port < 0 || port > 65535 || strlen(target) > 512 ||
      target[strspn(target, "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwx"
                            "yz0123456789@._-:[]%+")])
    return NULL;
  return spawn(cols, rows, kind, target, port);
}
