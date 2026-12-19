// The frontend owns VT state. This translation unit only transports bytes.
#define _GNU_SOURCE
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <stdio.h>
#include <windows.h>
#define API __declspec(dllexport)
typedef struct {
  HANDLE child, input, output, job;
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
  // An owned job also closes descendants which inherited the pipes.
  if (s->child && WaitForSingleObject(s->child, 50) == WAIT_TIMEOUT)
    TerminateProcess(s->child, 1);
  release(s->job);
  release(s->child);
  free(s);
}
API Session *sv_start(int cols, int rows) {
  (void)cols;
  (void)rows;
  Session *s = calloc(1, sizeof(*s));
  if (!s)
    return NULL;
  SECURITY_ATTRIBUTES inherit = {sizeof(inherit), NULL, TRUE};
  HANDLE in = NULL, out = NULL;
  wchar_t shell[MAX_PATH], pipe[128], cmd[] = L"cmd.exe /D /Q";
  PROCESS_INFORMATION process = {0};
  STARTUPINFOEXW si = {0};
  SIZE_T bytes = 0;
  BOOL initialized = FALSE;
  UINT n = GetSystemDirectoryW(shell, MAX_PATH);
  if (!n || n > MAX_PATH - 10)
    goto fail;
  wcscat(shell, L"\\cmd.exe");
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
  HANDLE allowed[] = {in, out};
  InitializeProcThreadAttributeList(NULL, 1, 0, &bytes);
  si.lpAttributeList = malloc(bytes);
  if (!si.lpAttributeList ||
      !InitializeProcThreadAttributeList(si.lpAttributeList, 1, 0, &bytes))
    goto fail;
  initialized = TRUE;
  if (!UpdateProcThreadAttribute(si.lpAttributeList, 0,
                                 PROC_THREAD_ATTRIBUTE_HANDLE_LIST, allowed,
                                 sizeof(allowed), NULL, NULL))
    goto fail;
  si.StartupInfo.cb = sizeof(si);
  si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
  si.StartupInfo.hStdInput = in;
  si.StartupInfo.hStdOutput = si.StartupInfo.hStdError = out;
  s->job = CreateJobObjectW(NULL, NULL);
  JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {0};
  limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
  if (!s->job ||
      !SetInformationJobObject(s->job, JobObjectExtendedLimitInformation,
                               &limits, sizeof(limits)))
    goto fail;
  if (!CreateProcessW(shell, cmd, NULL, NULL, TRUE,
                      EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW |
                          CREATE_SUSPENDED,
                      NULL, NULL, &si.StartupInfo, &process))
    goto fail;
  s->child = process.hProcess;
  if (!AssignProcessToJobObject(s->job, s->child) ||
      ResumeThread(process.hThread) == (DWORD)-1)
    goto fail;
  release(process.hThread);
  release(in);
  release(out);
  DeleteProcThreadAttributeList(si.lpAttributeList);
  free(si.lpAttributeList);
  return s;
fail:
  fprintf(stderr, "Silver pipes failed: %lu\n", GetLastError());
  release(process.hThread);
  release(in);
  release(out);
  if (initialized)
    DeleteProcThreadAttributeList(si.lpAttributeList);
  free(si.lpAttributeList);
  sv_end(s);
  return NULL;
}
API int sv_read(Session *s, void *dst, uint32_t size) {
  DWORD avail, got;
  if (!PeekNamedPipe(s->output, NULL, 0, NULL, &avail, NULL))
    return GetLastError() == ERROR_BROKEN_PIPE ? -1 : -2;
  if (!avail)
    return WaitForSingleObject(s->child, 0) == WAIT_OBJECT_0 ? -1 : 0;
  return ReadFile(s->output, dst, avail < size ? avail : size, &got, NULL)
             ? (int)got
             : -2;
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
Session *sv_start(int cols, int rows) {
  Session *s = calloc(1, sizeof(*s));
  if (!s)
    return NULL;
  struct winsize ws = {.ws_col = cols, .ws_row = rows};
  const char *shell = getenv("SHELL");
  if (!shell || shell[0] != '/')
    shell = "/bin/sh";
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
    char *args[] = {(char *)shell, "-i", NULL};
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
