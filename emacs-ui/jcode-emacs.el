;;; jcode-emacs.el --- Emacs UI client for jcode -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; Author: jcode contributors
;; Version: 0.1.0
;; Package-Requires: ((emacs "27.1"))
;; Keywords: tools, convenience
;; URL: https://github.com/orlfly/jcode

;; This file is part of jcode-emacs.

;;; Commentary:

;; Emacs front end for jcode, speaking the stable harness API v1 over
;; `jcode api-bridge --stdio' (NDJSON).  This milestone (M0) provides the
;; plugin skeleton, handshake, framing, and request correlation.  The
;; full transcript UI lands in later milestones; `jcode-emacs' currently
;; connects, performs `hello', and reports the server version and
;; negotiated capabilities.

;;; Code:

(defgroup jcode-emacs nil
  "Emacs UI client for jcode."
  :group 'external
  :prefix "jcode-emacs-")

(defcustom jcode-emacs-jcode-command "jcode"
  "Path to (or executable name of) the jcode binary.
The binary is invoked as `jcode api-bridge --stdio'.  An absolute path
bypasses `executable-find'."
  :type 'string
  :group 'jcode-emacs)

(defcustom jcode-emacs-transport 'stdio
  "Transport used to reach the jcode harness API.
`stdio' spawns `jcode api-bridge --stdio' (recommended).  `socket'
connects to an existing Unix API socket instead."
  :type '(choice (const :tag "stdio subprocess" stdio)
                 (const :tag "Unix API socket" socket))
  :group 'jcode-emacs)

(defcustom jcode-emacs-stream-flush-interval 0.05
  "Seconds between coalesced UI flushes of streaming events.
Used by the streaming renderer; the protocol layer only queues frames."
  :type 'number
  :group 'jcode-emacs)

(defcustom jcode-emacs-tool-output-limit 8192
  "Maximum number of bytes of tool output shown before folding.
The remainder is hidden behind a TAB-expandable overlay."
  :type 'integer
  :group 'jcode-emacs)

(defcustom jcode-emacs-tool-preview-lines 12
  "Maximum number of diff preview lines shown for edit tool cards.
Aligned with the TUI inline diff limit; longer diffs show the first
half and last half separated by a hidden-lines marker."
  :type 'integer
  :group 'jcode-emacs)

(defcustom jcode-emacs-fold-hint t
  "When non-nil, folded header lines end with a short TAB expansion hint.
Set to nil to hide the `（TAB 展开）' suffix while keeping the fold
glyphs and key bindings."
  :type 'boolean
  :group 'jcode-emacs)

(defcustom jcode-emacs-auto-info-windows '(overview)
  "Info windows to open automatically when a session is opened or switched.
Valid elements are the symbols `overview', `memory' and `commits'.
Set to nil to disable automatic info windows.  Automatic windows never
take focus away from the session input buffer."
  :type '(repeat (choice (const overview) (const memory) (const commits)))
  :group 'jcode-emacs)

(defcustom jcode-emacs-use-posframe nil
  "When non-nil, show info windows in a posframe child frame.
Requires the posframe package and a graphical frame; info windows
gracefully fall back to normal `display-buffer' behavior otherwise.
Set to `auto' to prefer posframe whenever it is available."
  :type '(choice (const :tag "Never" nil)
                 (const :tag "When available" auto)
                 (const :tag "Always (error if unavailable)" t))
  :group 'jcode-emacs)

(defcustom jcode-emacs-follow-output t
  "When non-nil, keep transcript windows that are at the bottom following output.
Windows scrolled into history are left alone until
`jcode-emacs-scroll-to-bottom' or a manual return to the bottom."
  :type 'boolean
  :group 'jcode-emacs)

(defcustom jcode-emacs-working-directory nil
  "Default working directory for new jcode sessions.
When nil, use the `default-directory' at the time `jcode-emacs' is
invoked.  When set to a directory, that directory is used even if the
current buffer is visiting another project."
  :type '(choice (const :tag "Use invocation buffer directory" nil)
                 directory)
  :group 'jcode-emacs)

(defcustom jcode-emacs-prompt-working-directory t
  "When non-nil, `M-x jcode-emacs' prompts for the working directory.
The prompt defaults to the current buffer's `default-directory' (or
`jcode-emacs-working-directory' when set) and is shown only for
interactive invocations; batch and other non-interactive calls never
open a minibuffer prompt.  Set this to nil to skip the prompt and use
the buffer directory directly.  `C-u M-x jcode-emacs' prompts once
regardless of this option."
  :type 'boolean
  :group 'jcode-emacs)

(defcustom jcode-emacs-prefix "C-c j"
  "Key prefix for jcode-emacs commands in transcript/input buffers.
Set to nil or an empty string to skip installing buffer-local bindings.
The binding is installed in `jcode-emacs-mode-map' and the chat/input
mode maps; the user's global map is never modified."
  :type '(choice (string :tag "Key sequence") (const :tag "Disabled" nil))
  :set (lambda (symbol value)
         (set-default symbol value)
         (when (fboundp 'jcode-emacs-install-keybindings)
           (jcode-emacs-install-keybindings)))
  :group 'jcode-emacs)

(defcustom jcode-emacs-reconnect-max-attempts 5
  "Maximum consecutive reconnect attempts after a bridge disconnect."
  :type 'integer
  :group 'jcode-emacs)

(defcustom jcode-emacs-reconnect-initial-delay 0.1
  "Initial reconnect delay in seconds (doubles up to the max delay)."
  :type 'number
  :group 'jcode-emacs)

(defcustom jcode-emacs-reconnect-max-delay 5.0
  "Maximum delay in seconds between reconnect attempts."
  :type 'number
  :group 'jcode-emacs)

(defcustom jcode-emacs-reconnect-backoff-factor 2.0
  "Multiplier applied to the reconnect delay after each failed attempt."
  :type 'number
  :group 'jcode-emacs)

(defcustom jcode-emacs-archive-on-kill nil
  "When non-nil, archive sessions created by this client on `kill-buffer'.
Default nil: killing a buffer only detaches and ends the bridge process."
  :type 'boolean
  :group 'jcode-emacs)

(defcustom jcode-emacs-input-window-height 0.2
  "Height of the input window opened below the transcript.
A float is a fraction of the available window height (0.2 = 20%); an
integer is a number of lines.  The value is clamped to at least
`window-min-height' and falls back to filling the window on tiny frames."
  :type 'number
  :group 'jcode-emacs)

(defconst jcode-emacs-version "0.1.0"
  "Version of the jcode-emacs package.")

(defconst jcode-emacs--client-name
  (format "jcode-emacs/%s" jcode-emacs-version)
  "Client identity sent in the harness API `hello' request.")

(defvar jcode-emacs--last-status nil
  "Most recent human-readable connection status message.")

(defvar-local jcode-emacs--buffer-connection nil
  "Connection associated with this buffer, if any.
Killing the buffer stops its bridge process.")

;; Make the bundled lisp/ modules loadable directly from a checkout.
(let ((dir (file-name-directory (or load-file-name buffer-file-name))))
  (when dir
    (let ((lisp-dir (expand-file-name "lisp" dir)))
      (when (file-directory-p lisp-dir)
        (add-to-list 'load-path lisp-dir)))))

(require 'jcode-emacs-protocol)
(require 'jcode-emacs-transport)
(require 'jcode-emacs-session)
(require 'jcode-emacs-render)
(require 'jcode-emacs-chat-mode)
(require 'jcode-emacs-input)
(require 'jcode-emacs-tools)
(require 'jcode-emacs-panels)
(require 'jcode-emacs-side-window)
(require 'jcode-emacs-info-windows)
(require 'jcode-emacs-sessions)
(require 'jcode-emacs-commands)

(defun jcode-emacs--check-platform ()
  "Signal a readable error on platforms without `jcode api-bridge --stdio'."
  (when (eq system-type 'windows-nt)
    (user-error
     "jcode-emacs does not support Windows (jcode api-bridge --stdio is Unix-only)")))

(defun jcode-emacs--resolve-executable ()
  "Return the resolved jcode executable path, or nil."
  (jcode-emacs-transport--resolve-executable jcode-emacs-jcode-command))

(defun jcode-emacs--clean-error-message (message)
  "Return MESSAGE without duplicated jcode/error prefixes."
  (let ((s (or message "unknown error")))
    (while (string-match "\\`\\(?:jcode-emacs\\|jcode\\|error\\):[ \\t]*" s)
      (setq s (substring s (match-end 0))))
    (if (string-empty-p s) "unknown error" s)))

(defun jcode-emacs--status-string (conn)
  "Return a human-readable status string for CONN."
  (let ((status (jcode-emacs--connection-status conn))
        (attempts (or (jcode-emacs--connection-reconnect-attempts conn) 0))
        (max-attempts (if (boundp 'jcode-emacs-reconnect-max-attempts)
                          jcode-emacs-reconnect-max-attempts
                        5)))
    (pcase status
      ('connecting (format "jcode-emacs: connecting...%s"
                           (if (> attempts 0)
                               (format " (reconnect attempt %d/%d)" attempts max-attempts)
                             "")))
      ('ready
       (format "jcode-emacs: connected to %s (capabilities: %s)"
               (or (jcode-emacs--connection-server-version conn) "jcode")
               (if (jcode-emacs--connection-capabilities conn)
                   (mapconcat #'identity
                              (jcode-emacs--connection-capabilities conn)
                              ", ")
                 "(none)")))
      ('disconnected
       (let ((suffix
              (cond
               ((jcode-emacs--connection-reconnect-timer conn)
                (format " (reconnect %d/%d scheduled)"
                        (1+ attempts) max-attempts))
               ((> attempts 0)
                (format " (reconnect attempts %d/%d)" attempts max-attempts))
               (t ""))))
         (concat "jcode-emacs: disconnected" suffix)))
      ('error
       (format "jcode-emacs: error: %s"
               (jcode-emacs--clean-error-message
                (jcode-emacs--connection-last-error conn))))
      (_ "jcode-emacs: idle"))))

(defun jcode-emacs--display-status (conn)
  "Display CONN's status in the message area and record it."
  (let ((msg (jcode-emacs--status-string conn)))
    (setq jcode-emacs--last-status msg)
    (message "%s" msg)))

(defun jcode-emacs--kill-buffer-cleanup ()
  "Stop this buffer's bridge process when the buffer is killed."
  (let ((conn jcode-emacs--buffer-connection))
    (when (and conn (eq conn jcode-emacs--connection))
      (ignore-errors (jcode-emacs-transport-stop conn))
      (setq jcode-emacs--connection nil))))

(defun jcode-emacs--watch-buffer (buffer conn)
  "Associate CONN with BUFFER and clean up when BUFFER is killed."
  (with-current-buffer buffer
    (setq jcode-emacs--buffer-connection conn)
    (add-hook 'kill-buffer-hook #'jcode-emacs--kill-buffer-cleanup nil t)))

(defun jcode-emacs--kill-emacs-cleanup ()
  "Stop every active bridge connection when Emacs exits, without status noise.
This includes the global connection and per-session connections kept
outside `jcode-emacs--connection'.  Normal disconnects still report
through `jcode-emacs--display-status'."
  (let (connections)
    (when (and (boundp 'jcode-emacs--connection) jcode-emacs--connection)
      (push jcode-emacs--connection connections))
    (when (fboundp 'jcode-emacs-session-list)
      (dolist (session (jcode-emacs-session-list))
        (let ((conn (jcode-emacs--session-connection session)))
          (when conn (push conn connections)))))
    (dolist (buffer (buffer-list))
      (when (buffer-live-p buffer)
        (let ((conn (buffer-local-value 'jcode-emacs--buffer-connection buffer)))
          (when (jcode-emacs--connection-p conn)
            (push conn connections)))))
    ;; Exit cleanup must not print `jcode-emacs: disconnected' to the
    ;; minibuffer/batch output; normal disconnect paths keep the callback.
    (dolist (conn (delete-dups connections))
      (setf (jcode-emacs--connection-status-callback conn) nil)
      (ignore-errors (jcode-emacs-transport-stop conn)))
    (setq jcode-emacs--connection nil)))

(add-hook 'kill-emacs-hook #'jcode-emacs--kill-emacs-cleanup)

(defun jcode-emacs--normalize-working-directory (directory)
  "Return DIRECTORY as an absolute path with a trailing slash.
Nil or an empty string falls back to `default-directory'."
  (file-name-as-directory
   (expand-file-name
    (if (and (stringp directory) (not (string-empty-p directory)))
        directory
      default-directory))))

(defun jcode-emacs--resolve-working-directory ()
  "Resolve the working directory for a new client session.
`C-u' or `jcode-emacs-prompt-working-directory' asks with
`read-directory-name', but only when called interactively and not in
batch.  The default value is `jcode-emacs-working-directory', or
`default-directory' when nil.  Signals a readable `user-error' when the
resolved path is missing or is not a directory."
  (let* ((interactive-entry (and (not noninteractive)
                                 (called-interactively-p 'interactive)))
         (ask (and interactive-entry
                   (or current-prefix-arg
                       jcode-emacs-prompt-working-directory)))
         (default (jcode-emacs--normalize-working-directory
                   (or jcode-emacs-working-directory default-directory)))
         (chosen (if ask
                     (read-directory-name "Working directory: "
                                          default nil t)
                   default))
         (dir (jcode-emacs--normalize-working-directory chosen)))
    (unless (file-directory-p dir)
      (user-error "Working directory does not exist or is not a directory: %s"
                  dir))
    dir))

(defun jcode-emacs--connection-effective-working-dir (conn)
  "Return CONN's current session directory, falling back to its launch dir."
  (let ((session (jcode-emacs--connection-session conn)))
    (or (and session (jcode-emacs--session-working-dir session))
        (jcode-emacs--connection-working-dir conn))))

(defun jcode-emacs--connect (owner-buffer &optional working-dir)
  "Create and start a connection owned by OWNER-BUFFER.
WORKING-DIR is recorded on the connection before the `hello' handshake
so late ready callbacks cannot pick up an unrelated buffer directory."
  (let ((conn (jcode-emacs--connection-create
               :transport jcode-emacs-transport
               :owner-buffer owner-buffer
               :working-dir (jcode-emacs--normalize-working-directory
                             working-dir)
               :event-handler (lambda (_conn ev frame)
                                (jcode-emacs-session-route-event ev frame))
               :status-callback #'jcode-emacs--display-status)))
    (setq jcode-emacs--connection conn)
    (when owner-buffer
      (jcode-emacs--watch-buffer owner-buffer conn))
    (when (jcode-emacs-transport-start conn)
      (jcode-emacs-protocol-hello conn))
    conn))

(defun jcode-emacs--enter-dialogue (conn working-dir)
  "Guide an interactive user from CONN to a usable session UI.
Lists sessions: with existing visible sessions shows the session picker;
otherwise creates a new session in WORKING-DIR.  WORKING-DIR was
captured before the connection started, so switching buffers while the
handshake is in flight cannot change it."
  (let ((dir (jcode-emacs--normalize-working-directory working-dir)))
    (jcode-emacs-sessions-list
     conn nil
     (lambda (infos)
       (if (jcode-emacs-sessions-visible infos)
           (jcode-emacs-session-picker conn)
         (jcode-emacs-new-session conn dir))))))

;;;###autoload
(defun jcode-emacs ()
  "Connect to jcode through the harness API v1.
Starts `jcode api-bridge --stdio', performs the `hello' handshake, and
reports the server version and capabilities in the message area.  The
working directory is captured before connecting.  With `C-u' or when
`jcode-emacs-prompt-working-directory' is non-nil, prompts for it first;
non-interactive calls never prompt."
  (interactive)
  (jcode-emacs--check-platform)
  (let* ((interactive-entry (and (not noninteractive)
                                 (called-interactively-p 'interactive)))
         (working-dir
          (jcode-emacs--resolve-working-directory))
         (existing jcode-emacs--connection)
         (conn
          (if (and existing
                   (memq (jcode-emacs--connection-status existing) '(connecting ready))
                   (or (not (jcode-emacs--connection-process existing))
                       (process-live-p (jcode-emacs--connection-process existing))))
              (progn
                (jcode-emacs--display-status existing)
                (when (and interactive-entry
                           (eq (jcode-emacs--connection-status existing) 'ready)
                           (not (equal working-dir
                                       (jcode-emacs--connection-effective-working-dir
                                        existing))))
                  ;; Do not silently reuse a session rooted in another
                  ;; project: create a session in the requested directory.
                  ;; Record the new directory first so repeated M-x calls
                  ;; while the session is being created stay idempotent.
                  (message "jcode-emacs: starting a new session in %s"
                           working-dir)
                  (setf (jcode-emacs--connection-working-dir existing)
                        working-dir)
                  (jcode-emacs-new-session existing working-dir))
                existing)
            (when (and (eq jcode-emacs-transport 'stdio)
                       (not (jcode-emacs--resolve-executable)))
              (user-error
               "jcode executable not found: %s (customize `jcode-emacs-jcode-command')"
               jcode-emacs-jcode-command))
            (condition-case err
                (jcode-emacs--connect (current-buffer) working-dir)
              (user-error
               (signal (car err) (cdr err)))
              (error
               (user-error "jcode-emacs: %s"
                           (jcode-emacs--clean-error-message
                            (error-message-string err))))))))
    (when (and interactive-entry conn)
      ;; Avoid queuing duplicate entry callbacks on repeated M-x while
      ;; the connection is still handshaking.
      (unless (jcode-emacs--connection-dialogue-entry conn)
        (setf (jcode-emacs--connection-dialogue-entry conn) t)
        (jcode-emacs-protocol-when-ready
         conn
         (lambda (ready-conn)
           (jcode-emacs--enter-dialogue ready-conn working-dir)))))
    conn))

(provide 'jcode-emacs)

;;; jcode-emacs.el ends here
