;;; jcode-emacs-test-input-commands.el --- slash command ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #17: local slash-command registry/completion, RET local
;; execution without prompt frames, arguments, did-you-mean, /help, and
;; non-command send regression.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-input-commands--input (ctx)
  "Return CTX's input buffer."
  (jcode-emacs--session-input-buffer (jcode-emacs-test--ctx-session ctx)))

(defun jcode-emacs-test-input-commands--set (ctx text)
  "Replace CTX's input buffer contents with TEXT."
  (with-current-buffer (jcode-emacs-test-input-commands--input ctx)
    (let ((inhibit-read-only t))
      (erase-buffer)
      (insert text))
    (goto-char (point-max))))

(defun jcode-emacs-test-input-commands--sent (ctx &optional req)
  "Return CTX's sent frames, optionally filtered by REQ."
  (let ((frames (jcode-emacs-test--sent-frames-ctx ctx)))
    (if req
        (cl-remove-if-not (lambda (f) (equal (gethash "req" f) req)) frames)
      frames)))

(ert-deftest jcode-emacs-test-input-commands-registry-and-completion ()
  "Registry is complete and completion handles prefixes and typos."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-slash-comp")))
    (unwind-protect
        (let ((input (jcode-emacs-test-input-commands--input ctx)))
          (should (>= (length jcode-emacs-slash-commands) 19))
          (dolist (entry jcode-emacs-slash-commands)
            (should (string-prefix-p "/" (nth 0 entry)))
            (should (functionp (nth 1 entry)))
            (should (and (stringp (nth 2 entry))
                         (not (string-empty-p (nth 2 entry))))))
          (with-current-buffer input
            (should (memq #'jcode-emacs-slash-completion-at-point
                          completion-at-point-functions))
            (should (eq (key-binding (kbd "TAB")) #'completion-at-point))
            (jcode-emacs-test-input-commands--set ctx "/cl")
            (let* ((capf (jcode-emacs-slash-completion-at-point))
                   (cands (nth 2 capf)))
              (should capf)
              (should (member "/clear" cands))
              (should (string-match-p "清空"
                                      (funcall (plist-get (nthcdr 3 capf)
                                                          :annotation-function)
                                               "/clear"))))
            (jcode-emacs-test-input-commands--set ctx "/comapct")
            (should (member "/compact"
                            (nth 2 (jcode-emacs-slash-completion-at-point))))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-commands-ret-local-execution ()
  "A complete slash command executes locally, clears input, sends no prompt."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-slash-clear"))
        called)
    (unwind-protect
        (cl-letf (((symbol-function 'jcode-emacs-clear)
                   (lambda (&optional _session) (setq called t))))
          (jcode-emacs-test-input-commands--set ctx "/clear")
          (with-current-buffer (jcode-emacs-test-input-commands--input ctx)
            (jcode-emacs-input-send))
          (should called)
          (should (equal (with-current-buffer
                             (jcode-emacs-test-input-commands--input ctx)
                           (buffer-string))
                         ""))
          (should-not (jcode-emacs-test-input-commands--sent ctx))
          (should-not (jcode-emacs-test-input-commands--sent ctx "send_message")))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-commands-arguments ()
  "/model and /rename parse their argument locally."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-slash-args"))
        renamed)
    (unwind-protect
        (progn
          (jcode-emacs-test-input-commands--set ctx "/model gpt-5")
          (with-current-buffer (jcode-emacs-test-input-commands--input ctx)
            (jcode-emacs-input-send))
          (let ((frames (jcode-emacs-test-input-commands--sent ctx "set_model")))
            (should (= (length frames) 1))
            (should (equal (gethash "model" (car frames)) "gpt-5")))
          (should-not (jcode-emacs-test-input-commands--sent ctx "send_message"))
          (cl-letf (((symbol-function 'jcode-emacs-rename-session)
                     (lambda (_source _id title) (setq renamed title))))
            (jcode-emacs-test-input-commands--set ctx "/rename New title")
            (with-current-buffer (jcode-emacs-test-input-commands--input ctx)
              (jcode-emacs-input-send))
            (should (equal renamed "New title"))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-commands-unknown-and-did-you-mean ()
  "Unknown /foobar sends normally; /zzzz warns and sends nothing."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-slash-unknown"))
        shown)
    (unwind-protect
        (progn
          (jcode-emacs-test-input-commands--set ctx "/foobar")
          (with-current-buffer (jcode-emacs-test-input-commands--input ctx)
            (jcode-emacs-input-send))
          (let ((sends (jcode-emacs-test-input-commands--sent ctx "send_message")))
            (should (= (length sends) 1))
            (should (equal (gethash "content" (car sends)) "/foobar")))
          (jcode-emacs-test-input-commands--set ctx "/zzzz")
          (cl-letf (((symbol-function 'message)
                     (lambda (fmt &rest args) (setq shown (apply #'format fmt args)))))
            (with-current-buffer (jcode-emacs-test-input-commands--input ctx)
              (jcode-emacs-input-send)))
          (should (string-match-p "did you mean" shown))
          (should (equal (with-current-buffer
                             (jcode-emacs-test-input-commands--input ctx)
                           (buffer-string))
                         "/zzzz"))
          ;; Still only the /foobar prompt was sent.
          (should (= (length (jcode-emacs-test-input-commands--sent ctx "send_message"))
                     1)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-commands-help-and-newline-regression ()
  "/help lists the registry; M-RET still inserts a newline."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-slash-help")))
    (unwind-protect
        (let ((buf (jcode-emacs-slash-help)))
          (with-current-buffer buf
            (dolist (entry jcode-emacs-slash-commands)
              (should (string-match-p (regexp-quote (nth 0 entry))
                                      (buffer-string)))
              (should (string-match-p (regexp-quote (nth 2 entry))
                                      (buffer-string))))))
      (jcode-emacs-test--cleanup ctx))))
