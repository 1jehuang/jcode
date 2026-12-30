;;; jcode-emacs-test-working-dir.el --- working_dir normalization ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Regression coverage for #9: create_session must send an absolute
;; `working_dir' even when `default-directory' (or `read-directory-name')
;; abbreviates a path under $HOME as "~/...".

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-working-dir--last-create (ctx)
  "Return the most recent `create_session' request frame in CTX."
  (car (last (cl-remove-if-not
              (lambda (frame)
                (equal (gethash "req" frame) "create_session"))
              (jcode-emacs-test--sent-frames-ctx ctx)))))

(ert-deftest jcode-emacs-test-working-dir-expands-tilde-for-new-session ()
  "new-session expands an abbreviated ~/ default-directory for create_session."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-tilde"))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (default-directory "~/")
         (expected (expand-file-name "~/")))
    (unwind-protect
        (progn
          (jcode-emacs-new-session conn)
          (let* ((req (jcode-emacs-test-working-dir--last-create ctx))
                 (wd (and req (gethash "working_dir" req))))
            (should req)
            (should (stringp wd))
            (should (file-name-absolute-p wd))
            (should-not (string-prefix-p "~" wd))
            (should (equal wd expected))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-working-dir-absolute-path-unchanged ()
  "An already absolute working_dir is sent unchanged."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-abs"))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (dir (expand-file-name "/tmp/jcode-work-dir/"))
         (default-directory dir))
    (unwind-protect
        (progn
          (jcode-emacs-sessions-create conn dir)
          (let* ((req (jcode-emacs-test-working-dir--last-create ctx))
                 (wd (and req (gethash "working_dir" req))))
            (should req)
            (should (equal wd dir))
            (should (file-name-absolute-p wd))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-working-dir-expands-read-directory-name ()
  "Interactive `read-directory-name' result (unexpanded ~/) is expanded."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-prefix"))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (default-directory "/tmp/"))
    (unwind-protect
        (progn
          (cl-letf (((symbol-function 'called-interactively-p)
                     (lambda (&optional _kind) t))
                    ((symbol-function 'read-directory-name)
                     (lambda (&rest _) "~/abbrev-dir/")))
            (let ((current-prefix-arg '(4)))
              (jcode-emacs-new-session conn)))
          (let* ((req (jcode-emacs-test-working-dir--last-create ctx))
                 (wd (and req (gethash "working_dir" req))))
            (should req)
            (should (equal wd (expand-file-name "~/abbrev-dir/")))
            (should (file-name-absolute-p wd))
            (should-not (string-prefix-p "~" wd))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-working-dir-omitted-when-empty ()
  "Create without working_dir does not send a working_dir field."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-none"))
         (conn (jcode-emacs-test--ctx-conn ctx)))
    (unwind-protect
        (progn
          (jcode-emacs-sessions-create conn)
          (let ((req (jcode-emacs-test-working-dir--last-create ctx)))
            (should req)
            (should-not (gethash "working_dir" req))))
      (jcode-emacs-test--cleanup ctx))))

(cl-defstruct (jcode-emacs-test-working-dir--entry
               (:constructor jcode-emacs-test-working-dir--make-entry))
  conn
  sent)

(defun jcode-emacs-test-working-dir--new-entry ()
  "Create a connecting fake connection plus captured send payloads."
  (let* ((entry (jcode-emacs-test-working-dir--make-entry :sent nil))
         (conn (jcode-emacs--connection-create
                :status 'connecting
                :send-function
                (lambda (payload)
                  (push payload
                        (jcode-emacs-test-working-dir--entry-sent entry))))))
    (setf (jcode-emacs-test-working-dir--entry-conn entry) conn)
    entry))

(defun jcode-emacs-test-working-dir--frames (entry)
  "Return parsed frames sent through ENTRY, oldest first."
  (mapcar (lambda (payload)
            (jcode-emacs-protocol-parse-line (string-trim payload)))
          (reverse (jcode-emacs-test-working-dir--entry-sent entry))))

(defun jcode-emacs-test-working-dir--entry-last-create (entry)
  "Return the most recent `create_session' request frame in ENTRY."
  (car (last (cl-remove-if-not
              (lambda (frame)
                (equal (gethash "req" frame) "create_session"))
              (jcode-emacs-test-working-dir--frames entry)))))

(defun jcode-emacs-test-working-dir--call-entry (entry &optional prefix)
  "Invoke `jcode-emacs' interactively against ENTRY, returning the dir passed.
ENTRY's fake connection is installed by a stubbed
`jcode-emacs--connect'; PREFIX becomes `current-prefix-arg'."
  (let (connect-dir)
    (cl-letf (((symbol-function 'jcode-emacs--connect)
               (lambda (_buffer &optional working-dir)
                 (setq connect-dir
                       (jcode-emacs--normalize-working-directory working-dir))
                 (setf (jcode-emacs--connection-working-dir
                        (jcode-emacs-test-working-dir--entry-conn entry))
                       connect-dir
                       jcode-emacs--connection
                       (jcode-emacs-test-working-dir--entry-conn entry))
                 (jcode-emacs-test-working-dir--entry-conn entry)))
              ((symbol-function 'called-interactively-p)
               (lambda (&optional _kind) t)))
      (let ((noninteractive nil)
            (current-prefix-arg prefix))
        (jcode-emacs)))
    connect-dir))

(defun jcode-emacs-test-working-dir--fire-ready (conn)
  "Mark CONN ready and run its queued ready callbacks."
  (setf (jcode-emacs--connection-status conn) 'ready)
  (let ((callbacks (nreverse (jcode-emacs--connection-ready-callbacks conn))))
    (setf (jcode-emacs--connection-ready-callbacks conn) nil)
    (dolist (callback callbacks)
      (funcall callback conn))))

(defun jcode-emacs-test-working-dir--feed-empty-sessions (entry)
  "Answer ENTRY's pending `list_sessions' request with an empty list."
  (let* ((request (car (last (cl-remove-if-not
                              (lambda (frame)
                                (equal (gethash "req" frame) "list_sessions"))
                              (jcode-emacs-test-working-dir--frames entry)))))
         (frame (make-hash-table :test 'equal)))
    (should request)
    (puthash "v" 1 frame)
    (puthash "reply_to" (gethash "id" request) frame)
    (puthash "ev" "sessions" frame)
    (puthash "sessions" [] frame)
    (jcode-emacs-transport-feed
     (jcode-emacs-test-working-dir--entry-conn entry)
     (concat (json-encode frame) "\n"))))

(ert-deftest jcode-emacs-test-working-dir-captured-before-handshake ()
  "Startup directory is captured before ready, not read in the callback."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (conn (jcode-emacs-test-working-dir--entry-conn entry))
         (jcode-emacs--connection nil)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory nil)
         (root-a (make-temp-file "jcode-proj-a-" t))
         (root-b (make-temp-file "jcode-proj-b-" t))
         (default-directory (file-name-as-directory root-a))
         (expected (file-name-as-directory root-a)))
    (unwind-protect
        (progn
          (should (equal (jcode-emacs-test-working-dir--call-entry entry)
                         expected))
          (should (equal (jcode-emacs--connection-working-dir conn) expected))
          ;; The handshake is still in flight; switch to another project.
          (let ((default-directory (file-name-as-directory root-b)))
            (jcode-emacs-test-working-dir--fire-ready conn)
            (jcode-emacs-test-working-dir--feed-empty-sessions entry))
          (let* ((request (jcode-emacs-test-working-dir--entry-last-create entry))
                 (working-dir (and request (gethash "working_dir" request))))
            (should request)
            (should (equal working-dir expected))
            (should (string-prefix-p
                     "jcode-proj-a-"
                     (file-name-nondirectory (directory-file-name working-dir))))))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory root-a t))
      (ignore-errors (delete-directory root-b t)))))

(ert-deftest jcode-emacs-test-working-dir-prefix-prompts ()
  "`C-u M-x jcode-emacs' prompts and creates the session in the chosen dir."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (jcode-emacs--connection nil)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory nil)
         (chosen (file-name-as-directory (make-temp-file "jcode-proj-c-" t)))
         (root-b (make-temp-file "jcode-proj-b-" t))
         (default-directory (file-name-as-directory root-b))
         (read-called nil))
    (unwind-protect
        (progn
          (cl-letf (((symbol-function 'read-directory-name)
                     (lambda (&rest _)
                       (setq read-called t)
                       chosen)))
            (should (equal (jcode-emacs-test-working-dir--call-entry entry '(4))
                           chosen)))
          (should read-called)
          (jcode-emacs-test-working-dir--fire-ready
           (jcode-emacs-test-working-dir--entry-conn entry))
          (jcode-emacs-test-working-dir--feed-empty-sessions entry)
          (let* ((request (jcode-emacs-test-working-dir--entry-last-create entry))
                 (working-dir (and request (gethash "working_dir" request))))
            (should request)
            (should (equal working-dir chosen))
            (should (file-name-absolute-p working-dir))))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory chosen t))
      (ignore-errors (delete-directory root-b t)))))

(ert-deftest jcode-emacs-test-working-dir-prompt-option-prompts ()
  "A non-nil `jcode-emacs-prompt-working-directory' prompts without C-u."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (jcode-emacs--connection nil)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory t)
         (chosen (file-name-as-directory (make-temp-file "jcode-proj-prompt-" t)))
         (root-b (make-temp-file "jcode-proj-b-" t))
         (default-directory (file-name-as-directory root-b))
         (read-called nil))
    (unwind-protect
        (progn
          (cl-letf (((symbol-function 'read-directory-name)
                     (lambda (&rest _)
                       (setq read-called t)
                       chosen)))
            (should (equal (jcode-emacs-test-working-dir--call-entry entry)
                           chosen)))
          (should read-called))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory chosen t))
      (ignore-errors (delete-directory root-b t)))))

(ert-deftest jcode-emacs-test-working-dir-prompt-default-enabled ()
  "The prompt option is enabled by default."
  (should (eq (default-value 'jcode-emacs-prompt-working-directory) t)))

(ert-deftest jcode-emacs-test-working-dir-default-prompt-args ()
  "Default interactive entry prompts once with the buffer directory prefilled."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (conn (jcode-emacs-test-working-dir--entry-conn entry))
         (jcode-emacs--connection nil)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory t)
         (root (make-temp-file "jcode-proj-default-" t))
         (default-directory (file-name-as-directory root))
         (read-args nil)
         (read-calls 0))
    (unwind-protect
        (progn
          (cl-letf (((symbol-function 'read-directory-name)
                     (lambda (&rest args)
                       (setq read-calls (1+ read-calls)
                             read-args args)
                       ;; Accept the prefilled default, like pressing RET.
                       (nth 1 args))))
            (should (equal (jcode-emacs-test-working-dir--call-entry entry)
                           (file-name-as-directory root))))
          (should (= read-calls 1))
          (should (equal read-args
                         (list "Working directory: "
                               (file-name-as-directory root)
                               nil t)))
          (jcode-emacs-test-working-dir--fire-ready conn)
          (jcode-emacs-test-working-dir--feed-empty-sessions entry)
          (let* ((request (jcode-emacs-test-working-dir--entry-last-create entry))
                 (working-dir (and request (gethash "working_dir" request))))
            (should request)
            (should (equal working-dir (file-name-as-directory root)))))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory root t)))))

(ert-deftest jcode-emacs-test-working-dir-default-prompt-expands-tilde ()
  "A ~/ reply from the default prompt becomes an absolute working_dir."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (conn (jcode-emacs-test-working-dir--entry-conn entry))
         (jcode-emacs--connection nil)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory t)
         (temporary-file-directory (file-name-as-directory (expand-file-name "~/")))
         (chosen (file-name-as-directory (make-temp-file "jcode-proj-x-" t)))
         (root (make-temp-file "jcode-proj-other-" t))
         (default-directory (file-name-as-directory root))
         (reply (abbreviate-file-name chosen)))
    (unwind-protect
        (progn
          (should (string-prefix-p "~/" reply))
          (cl-letf (((symbol-function 'read-directory-name)
                     (lambda (&rest _) reply)))
            (should (equal (jcode-emacs-test-working-dir--call-entry entry)
                           chosen)))
          (jcode-emacs-test-working-dir--fire-ready conn)
          (jcode-emacs-test-working-dir--feed-empty-sessions entry)
          (let* ((request (jcode-emacs-test-working-dir--entry-last-create entry))
                 (working-dir (and request (gethash "working_dir" request))))
            (should request)
            (should (equal working-dir chosen))
            (should (file-name-absolute-p working-dir))
            (should-not (string-prefix-p "~" working-dir))))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory chosen t))
      (ignore-errors (delete-directory root t)))))

(ert-deftest jcode-emacs-test-working-dir-nil-disables-prompt ()
  "Setting the option to nil skips the prompt and uses the buffer directory."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (jcode-emacs--connection nil)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory nil)
         (root (make-temp-file "jcode-proj-nil-" t))
         (default-directory (file-name-as-directory root))
         (read-called nil))
    (unwind-protect
        (progn
          (cl-letf (((symbol-function 'read-directory-name)
                     (lambda (&rest _) (setq read-called t) default-directory)))
            (should (equal (jcode-emacs-test-working-dir--call-entry entry)
                           (file-name-as-directory root))))
          (should-not read-called))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory root t)))))

(ert-deftest jcode-emacs-test-working-dir-noninteractive-never-prompts ()
  "Batch/non-interactive entry never calls `read-directory-name'."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (jcode-emacs--connection nil)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory t)
         (noninteractive t)
         (root-n (make-temp-file "jcode-proj-n-" t))
         (default-directory (file-name-as-directory root-n))
         (read-called nil)
         connect-dir)
    (unwind-protect
        (progn
          (cl-letf (((symbol-function 'read-directory-name)
                     (lambda (&rest _)
                       (setq read-called t)
                       "/tmp/should-not-be-used/"))
                    ((symbol-function 'jcode-emacs--connect)
                     (lambda (_buffer &optional working-dir)
                       (setq connect-dir
                             (jcode-emacs--normalize-working-directory
                              working-dir))
                       (setf jcode-emacs--connection
                             (jcode-emacs-test-working-dir--entry-conn entry))
                       jcode-emacs--connection)))
            (jcode-emacs))
          (should-not read-called)
          (should (equal connect-dir
                         (file-name-as-directory root-n))))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory root-n t)))))

(ert-deftest jcode-emacs-test-working-dir-custom-overrides-buffer ()
  "`jcode-emacs-working-directory' wins over the current buffer directory."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (jcode-emacs--connection nil)
         (root-custom (make-temp-file "jcode-proj-custom-" t))
         (jcode-emacs-working-directory (file-name-as-directory root-custom))
         (jcode-emacs-prompt-working-directory nil)
         (root-elsewhere (make-temp-file "jcode-proj-elsewhere-" t))
         (default-directory (file-name-as-directory root-elsewhere))
         (expected (file-name-as-directory root-custom)))
    (unwind-protect
        (progn
          (should (equal (jcode-emacs-test-working-dir--call-entry entry)
                         expected))
          (jcode-emacs-test-working-dir--fire-ready
           (jcode-emacs-test-working-dir--entry-conn entry))
          (jcode-emacs-test-working-dir--feed-empty-sessions entry)
          (let* ((request (jcode-emacs-test-working-dir--entry-last-create entry))
                 (working-dir (and request (gethash "working_dir" request))))
            (should request)
            (should (equal working-dir expected))))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory root-custom t))
      (ignore-errors (delete-directory root-elsewhere t)))))

(ert-deftest jcode-emacs-test-working-dir-ready-connection-other-dir ()
  "A ready connection in another directory starts a new session instead of reuse."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (conn (jcode-emacs-test-working-dir--entry-conn entry))
         (jcode-emacs--connection conn)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory nil)
         (root-old (make-temp-file "jcode-proj-old-" t))
         (root-new (make-temp-file "jcode-proj-new-" t))
         (default-directory (file-name-as-directory root-new))
         (new-session-args nil))
    (unwind-protect
        (progn
          (setf (jcode-emacs--connection-status conn) 'ready
                (jcode-emacs--connection-working-dir conn)
                (file-name-as-directory root-old))
          (cl-letf (((symbol-function 'jcode-emacs-new-session)
                     (lambda (source working-dir)
                       (setq new-session-args (list source working-dir)))))
            (jcode-emacs-test-working-dir--call-entry entry))
          (should (equal (cadr new-session-args)
                         (file-name-as-directory root-new))))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory root-old t))
      (ignore-errors (delete-directory root-new t)))))

(ert-deftest jcode-emacs-test-working-dir-repeated-mx-only-one-session ()
  "Two consecutive M-x calls from the same new directory create one session."
  (let* ((entry (jcode-emacs-test-working-dir--new-entry))
         (conn (jcode-emacs-test-working-dir--entry-conn entry))
         (jcode-emacs--connection conn)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory nil)
         (root-old (make-temp-file "jcode-proj-old-" t))
         (root-new (make-temp-file "jcode-proj-new-" t))
         (default-directory (file-name-as-directory root-new))
         (calls 0)
         (args nil))
    (unwind-protect
        (progn
          (setf (jcode-emacs--connection-status conn) 'ready
                (jcode-emacs--connection-working-dir conn)
                (file-name-as-directory root-old))
          (cl-letf (((symbol-function 'jcode-emacs-new-session)
                     (lambda (_source working-dir)
                       (setq calls (1+ calls)
                             args working-dir))))
            (jcode-emacs-test-working-dir--call-entry entry)
            (jcode-emacs-test-working-dir--call-entry entry))
          (should (= calls 1))
          (should (equal args (file-name-as-directory root-new)))
          (should (equal (jcode-emacs--connection-working-dir conn)
                         (file-name-as-directory root-new))))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory root-old t))
      (ignore-errors (delete-directory root-new t)))))

(ert-deftest jcode-emacs-test-working-dir-rejects-non-directory ()
  "A file path as working directory signals a readable `user-error'."
  (let ((file (make-temp-file "jcode-wd-file-")))
    (unwind-protect
        (let ((jcode-emacs-working-directory file)
              (jcode-emacs--connection nil)
              (noninteractive t))
          (let ((err (should-error (jcode-emacs) :type 'user-error)))
            (should (string-match-p "not a directory"
                                    (error-message-string err)))
            (should (string-match-p (regexp-quote (file-name-nondirectory file))
                                    (error-message-string err)))))
      (ignore-errors (delete-file file)))))

(ert-deftest jcode-emacs-test-working-dir-create-updates-connection ()
  "A successful create_session syncs the connection's recorded directory."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-sync"))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (dir (file-name-as-directory (make-temp-file "jcode-wd-sync-" t)))
         (old (file-name-as-directory (make-temp-file "jcode-wd-old-" t))))
    (unwind-protect
        (progn
          (setf (jcode-emacs--connection-working-dir conn) old)
          (jcode-emacs-sessions-create conn dir)
          (let* ((request (jcode-emacs-test-working-dir--last-create ctx))
                 (frame (make-hash-table :test 'equal))
                 (info (make-hash-table :test 'equal)))
            (should request)
            (puthash "session_id" "s-wd-sync" info)
            (puthash "title" "sync" info)
            (puthash "working_dir" dir info)
            (puthash "status" "idle" info)
            (puthash "v" 1 frame)
            (puthash "reply_to" (gethash "id" request) frame)
            (puthash "ev" "attached" frame)
            (puthash "session" info frame)
            (jcode-emacs-transport-feed
             conn (concat (json-encode frame) "\n"))
            (should (equal (jcode-emacs--connection-working-dir conn) dir))))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t))
      (ignore-errors (delete-directory old t)))))

(ert-deftest jcode-emacs-test-working-dir-commits-buffer-uses-session-dir ()
  "Session working dir reaches the commits info buffer's `default-directory'."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-commits"))
         (session (jcode-emacs-test--ctx-session ctx))
         (dir (file-name-as-directory (make-temp-file "jcode-wd-" t)))
         (info (make-hash-table :test 'equal))
         (buf nil))
    (unwind-protect
        (progn
          (puthash "session_id" "s-wd-commits" info)
          (puthash "working_dir" dir info)
          (jcode-emacs-sessions-apply-info session info)
          (should (equal (jcode-emacs--session-working-dir session) dir))
          (setq buf (jcode-emacs-commits session))
          (with-current-buffer buf
            (should (equal default-directory dir))))
      (when (buffer-live-p buf)
        (kill-buffer buf))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t)))))

(defun jcode-emacs-test-working-dir--feed-attached (ctx id dir)
  "Answer CTX's latest create_session with an attached session ID in DIR."
  (let* ((request (jcode-emacs-test-working-dir--last-create ctx))
         (frame (make-hash-table :test 'equal))
         (info (make-hash-table :test 'equal)))
    (should request)
    (puthash "session_id" id info)
    (puthash "title" id info)
    (puthash "working_dir" dir info)
    (puthash "status" "idle" info)
    (puthash "v" 1 frame)
    (puthash "reply_to" (gethash "id" request) frame)
    (puthash "ev" "attached" frame)
    (puthash "session" info frame)
    (jcode-emacs-transport-feed
     (jcode-emacs-test--ctx-conn ctx)
     (concat (json-encode frame) "\n"))))

(defun jcode-emacs-test-working-dir--create-count (ctx)
  "Return how many create_session requests CTX has sent."
  (cl-count-if (lambda (frame)
                 (equal (gethash "req" frame) "create_session"))
               (jcode-emacs-test--sent-frames-ctx ctx)))

(ert-deftest jcode-emacs-test-working-dir-header-line-visible ()
  "Transcript and input header lines show the session working_dir."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-header"))
         (session (jcode-emacs-test--ctx-session ctx))
         (dir (file-name-as-directory (make-temp-file "jcode-wd-header-" t)))
         (other (file-name-as-directory (make-temp-file "jcode-wd-other-" t)))
         (default-directory other))
    (unwind-protect
        (progn
          (should (string-empty-p (jcode-emacs-session-header-line nil)))
          (should (string-empty-p (jcode-emacs-input-header-line nil)))
          (setf (jcode-emacs--session-working-dir session) dir)
          (let ((header (jcode-emacs-session-header-line session)))
            (should-not (string-match-p (regexp-quote dir) header))
            (should-not (string-match-p (regexp-quote other) header)))
          (let ((input-header (jcode-emacs-input-header-line session)))
            (should (string-match-p (regexp-quote dir) input-header))
            (should-not (string-match-p (regexp-quote other) input-header)))
          (with-current-buffer (jcode-emacs--session-buffer session)
            (should-not (string-match-p
                         (regexp-quote dir)
                         (eval (cadr header-line-format) t))))
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (should header-line-format)
            (should (string-match-p
                     (regexp-quote dir)
                     (eval (cadr header-line-format) t)))))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t))
      (ignore-errors (delete-directory other t)))))

(ert-deftest jcode-emacs-test-working-dir-set-command-binding-args-same ()
  "C-c j d prompts once with the session dir default; same dir is a no-op."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-set-same"))
         (session (jcode-emacs-test--ctx-session ctx))
         (dir (file-name-as-directory (make-temp-file "jcode-wd-same-" t)))
         (args nil)
         (calls 0)
         (before (jcode-emacs-test-working-dir--create-count ctx)))
    (unwind-protect
        (progn
          (setf (jcode-emacs--session-working-dir session) dir)
          (with-current-buffer (jcode-emacs--session-buffer session)
            (should (eq (key-binding (kbd "C-c j d"))
                        #'jcode-emacs-set-working-directory)))
          (cl-letf (((symbol-function 'called-interactively-p)
                     (lambda (&optional _kind) t))
                    ((symbol-function 'read-directory-name)
                     (lambda (&rest a)
                       (setq calls (1+ calls)
                             args a)
                       dir)))
            (jcode-emacs-set-working-directory))
          (should (= calls 1))
          (should (equal args
                         (list "Working directory: " dir nil t)))
          (should (= (jcode-emacs-test-working-dir--create-count ctx)
                     before))
          (should (eq (jcode-emacs-session-get "s-wd-set-same") session)))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t)))))

(ert-deftest jcode-emacs-test-working-dir-set-command-creates-replacement ()
  "Selecting a new directory creates a session there and closes the old one."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-set-old"))
         (session (jcode-emacs-test--ctx-session ctx))
         (old-chat (jcode-emacs--session-buffer session))
         (old-input (jcode-emacs--session-input-buffer session))
         (old-dir (file-name-as-directory (make-temp-file "jcode-wd-old-" t)))
         (new-dir (file-name-as-directory (make-temp-file "jcode-wd-new-" t)))
         (default-directory old-dir))
    (unwind-protect
        (progn
          (setf (jcode-emacs--session-working-dir session) old-dir)
          (cl-letf (((symbol-function 'called-interactively-p)
                     (lambda (&optional _kind) t))
                    ((symbol-function 'read-directory-name)
                     (lambda (&rest _) new-dir)))
            (jcode-emacs-set-working-directory))
          (let* ((request (jcode-emacs-test-working-dir--last-create ctx))
                 (wd (and request (gethash "working_dir" request))))
            (should request)
            (should (equal wd new-dir))
            (should (file-name-absolute-p wd)))
          (should-not (jcode-emacs-session-get "s-wd-set-old"))
          (should-not (buffer-live-p old-chat))
          (should-not (buffer-live-p old-input))
          (jcode-emacs-test-working-dir--feed-attached ctx "s-wd-set-new" new-dir)
          (should (= (length (jcode-emacs-session-list)) 1))
          (let ((new (jcode-emacs-session-get "s-wd-set-new")))
            (should new)
            (should-not (string-match-p
                         (regexp-quote new-dir)
                         (jcode-emacs-session-header-line new)))
            (should (string-match-p
                     (regexp-quote new-dir)
                     (jcode-emacs-input-header-line new)))
            (should (buffer-live-p (jcode-emacs--session-buffer new)))
            (should (buffer-live-p (jcode-emacs--session-input-buffer new)))
            (should (= 2
                       (cl-count-if
                        (lambda (buf)
                          (with-current-buffer buf
                            (or (and (bound-and-true-p jcode-emacs--session)
                                     (memq jcode-emacs--session
                                           (list session new)))
                                (and (bound-and-true-p jcode-emacs-input--session)
                                     (memq jcode-emacs-input--session
                                           (list session new))))))
                        (buffer-list))))))
      (jcode-emacs-session--close-others nil)
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory old-dir t))
      (ignore-errors (delete-directory new-dir t)))))

(ert-deftest jcode-emacs-test-working-dir-set-command-noninteractive ()
  "Explicit directory argument never prompts."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-set-noninteractive"))
         (session (jcode-emacs-test--ctx-session ctx))
         (old-dir (file-name-as-directory (make-temp-file "jcode-wd-old-" t)))
         (new-dir (file-name-as-directory (make-temp-file "jcode-wd-new-" t)))
         (read-called nil))
    (unwind-protect
        (progn
          (setf (jcode-emacs--session-working-dir session) old-dir)
          (cl-letf (((symbol-function 'read-directory-name)
                     (lambda (&rest _) (setq read-called t) new-dir)))
            (jcode-emacs-set-working-directory new-dir))
          (should-not read-called)
          (let* ((request (jcode-emacs-test-working-dir--last-create ctx))
                 (wd (and request (gethash "working_dir" request))))
            (should request)
            (should (equal wd new-dir))))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory old-dir t))
      (ignore-errors (delete-directory new-dir t)))))

(ert-deftest jcode-emacs-test-working-dir-candidate-always-has-dir ()
  "Session picker candidate always includes working_dir."
  (let ((info (make-hash-table :test 'equal)))
    (puthash "session_id" "s-cand" info)
    (puthash "title" "/tmp/proj" info)
    (puthash "working_dir" "/tmp/proj" info)
    (puthash "updated_at_ms" 1700000000000 info)
    (should (string-match-p
             "/tmp/proj"
             (jcode-emacs-sessions-format-candidate info)))))

(ert-deftest jcode-emacs-test-working-dir-attach-header-uses-session-dir ()
  "Attach displays the SessionInfo working_dir, not the current buffer dir."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-attach"))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (dir (file-name-as-directory (make-temp-file "jcode-wd-attach-" t)))
         (other (file-name-as-directory (make-temp-file "jcode-wd-other-" t)))
         (default-directory other)
         (frame (make-hash-table :test 'equal))
         (info (make-hash-table :test 'equal)))
    (unwind-protect
        (progn
          (puthash "session_id" "s-wd-attach" info)
          (puthash "title" "Attached" info)
          (puthash "working_dir" dir info)
          (puthash "status" "idle" info)
          (puthash "v" 1 frame)
          (puthash "ev" "attached" frame)
          (puthash "session" info frame)
          (jcode-emacs-sessions-handle-attached frame conn)
          (let ((session (jcode-emacs-session-get "s-wd-attach")))
            (should session)
            (should (equal (jcode-emacs--session-working-dir session) dir))
            (should-not (equal (jcode-emacs--session-working-dir session)
                               default-directory))
            (let ((header (jcode-emacs-session-header-line session)))
              (should-not (string-match-p (regexp-quote dir) header))
              (should-not (string-match-p (regexp-quote other) header)))
            (let ((input-header (jcode-emacs-input-header-line session)))
              (should (string-match-p (regexp-quote dir) input-header))
              (should-not (string-match-p (regexp-quote other) input-header)))
            (with-current-buffer (jcode-emacs--session-buffer session)
              (should-not (string-match-p
                           (regexp-quote dir)
                           (eval (cadr header-line-format) t))))
            (with-current-buffer (jcode-emacs--session-input-buffer session)
              (should (string-match-p
                       (regexp-quote dir)
                       (eval (cadr header-line-format) t))))))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t))
      (ignore-errors (delete-directory other t)))))

(ert-deftest jcode-emacs-test-working-dir-missing-dir-warns-in-header ()
  "Attached session with a missing directory stays usable with a warning."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-missing"))
         (session (jcode-emacs-test--ctx-session ctx))
         (root (file-name-as-directory (make-temp-file "jcode-wd-missing-" t)))
         (dir (expand-file-name "gone/" root))
         (other (file-name-as-directory (make-temp-file "jcode-wd-other-" t)))
         (default-directory other)
         (info (make-hash-table :test 'equal)))
    (unwind-protect
        (progn
          (puthash "session_id" "s-wd-missing" info)
          (puthash "title" "Missing" info)
          (puthash "working_dir" dir info)
          (puthash "status" "idle" info)
          (jcode-emacs-sessions-apply-info session info)
          (should (equal (jcode-emacs--session-working-dir session) dir))
          (should-not (equal (jcode-emacs--session-working-dir session)
                             default-directory))
          (let ((header (jcode-emacs-session-header-line session)))
            (should-not (string-match-p (regexp-quote dir) header))
            (should-not (string-match-p "目录不存在" header))
            (should-not (string-match-p (regexp-quote other) header)))
          (let ((input-header (jcode-emacs-input-header-line session)))
            (should (string-match-p (regexp-quote dir) input-header))
            (should (string-match-p "目录不存在" input-header))
            (should (eq (get-text-property
                         (string-match "目录不存在" input-header)
                         'face input-header)
                        'jcode-emacs-warning-face))
            (should-not (string-match-p (regexp-quote other) input-header))))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory root t))
      (ignore-errors (delete-directory other t)))))

(ert-deftest jcode-emacs-test-working-dir-header-coexists-with-follow-pause ()
  "Directory and paused-follow hint appear together in one header line."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-follow"))
         (session (jcode-emacs-test--ctx-session ctx))
         (buffer (jcode-emacs--session-buffer session))
         (dir (file-name-as-directory (make-temp-file "jcode-wd-follow-" t)))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-follow-output t))
          (setf (jcode-emacs--session-working-dir session) dir)
          (delete-other-windows)
          (set-window-buffer (selected-window) buffer)
          (select-window (selected-window))
          (set-buffer buffer)
          (with-current-buffer buffer
            (jcode-emacs-render-user-message
             session (mapconcat (lambda (i) (format "line %02d" i))
                                (number-sequence 1 40) "\n")))
          (set-window-start (selected-window) 1)
          (set-window-point (selected-window) 1)
          (with-current-buffer buffer
            (jcode-emacs-render-follow-post-command))
          (should (window-parameter (selected-window)
                                    'jcode-emacs-follow-paused))
          (let ((header (jcode-emacs-session-header-line session)))
            (should-not (string-match-p (regexp-quote dir) header))
            (should (string-match-p "暂停跟随" header)))
          (let ((input-header (jcode-emacs-input-header-line session)))
            (should (string-match-p (regexp-quote dir) input-header))
            (should-not (string-match-p "暂停跟随" input-header))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t)))))

(provide 'jcode-emacs-test-working-dir)

;;; jcode-emacs-test-working-dir.el ends here
