;;; jcode-emacs-slash.el --- local slash-command mode for input buffers -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; The bridge does not interpret `/xxx' prompts, so slash commands are a
;; client-side input mode.  The registry below is the single source for
;; completion, RET execution and `/help'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'jcode-emacs-session)
(require 'jcode-emacs-render)

(declare-function jcode-emacs-help "jcode-emacs-commands" ())
(declare-function jcode-emacs-clear "jcode-emacs-commands" (&optional session))
(declare-function jcode-emacs-compact "jcode-emacs-commands" (&optional session))
(declare-function jcode-emacs-select-model "jcode-emacs-commands" (&optional session))
(declare-function jcode-emacs-set-model "jcode-emacs-commands" (&optional session model))
(declare-function jcode-emacs-show-model-routes "jcode-emacs-commands" (&optional session))
(declare-function jcode-emacs-session-picker "jcode-emacs-sessions" (&optional source include-archived))
(declare-function jcode-emacs-fork-session "jcode-emacs-sessions" (&optional source session-id))
(declare-function jcode-emacs-new-session "jcode-emacs-sessions" (&optional source working-dir))
(declare-function jcode-emacs-rename-session "jcode-emacs-sessions" (&optional source session-id title))
(declare-function jcode-emacs-todos "jcode-emacs-commands" (&optional session))
(declare-function jcode-emacs-overview "jcode-emacs-info-windows" (&optional session))
(declare-function jcode-emacs-memory "jcode-emacs-info-windows" (&optional session))
(declare-function jcode-emacs-commits "jcode-emacs-info-windows" (&optional session))
(declare-function jcode-emacs-side-window-toggle "jcode-emacs-side-window" (&optional session))
(declare-function jcode-emacs-focus-input "jcode-emacs-commands" (&optional session))
(declare-function jcode-emacs-cancel "jcode-emacs-tools" (&optional session))
(declare-function jcode-emacs-soft-interrupt "jcode-emacs-tools" (&optional session content urgent))

(defconst jcode-emacs-slash-commands
  '(("/help" jcode-emacs-slash-help "显示 / 命令列表" nil)
    ("/clear" jcode-emacs-clear "清空当前对话" nil)
    ("/compact" jcode-emacs-compact "压缩上下文" nil)
    ("/model" jcode-emacs-slash-model "切换模型；/model <id> 直接设置" t)
    ("/models" jcode-emacs-show-model-routes "查看模型路由" nil)
    ("/resume" jcode-emacs-session-picker "恢复或切换会话" nil)
    ("/sessions" jcode-emacs-session-picker "列出会话" nil)
    ("/fork" jcode-emacs-fork-session "分叉当前会话" nil)
    ("/rename" jcode-emacs-slash-rename "重命名会话；/rename <标题>" t)
    ("/new" jcode-emacs-slash-new "新建会话；/new [目录]" t)
    ("/todos" jcode-emacs-todos "查看 todo 列表" nil)
    ("/overview" jcode-emacs-overview "查看会话概览" nil)
    ("/memory" jcode-emacs-memory "查看记忆" nil)
    ("/commits" jcode-emacs-commits "查看 git commits" nil)
    ("/side" jcode-emacs-side-window-toggle "开关侧窗" nil)
    ("/focus" jcode-emacs-focus-input "聚焦输入窗" nil)
    ("/cancel" jcode-emacs-cancel "取消当前 turn" nil)
    ("/interrupt" jcode-emacs-slash-interrupt "发送软中断；/interrupt <内容>" t)
    ("/quit" jcode-emacs-slash-quit "关闭当前会话窗口" t))
  "Local slash commands: (TOKEN HANDLER DESCRIPTION TAKES-ARG).")

(defun jcode-emacs-slash--token-and-arg (text)
  "Split TEXT into (TOKEN . ARG), trimming surrounding whitespace."
  (let* ((trimmed (string-trim text))
         (split (string-match "[ \t\n]" trimmed)))
    (if split
        (cons (substring trimmed 0 split)
              (string-trim (substring trimmed split)))
      (cons trimmed nil))))

(defun jcode-emacs-slash-command (token)
  "Return the registry entry for TOKEN, or nil."
  (assoc token jcode-emacs-slash-commands))

(defun jcode-emacs-slash--distance (a b)
  "Return case-insensitive `string-distance' between A and B."
  (string-distance (downcase a) (downcase b)))

(defun jcode-emacs-slash-suggestions (needle &optional limit)
  "Return up to LIMIT command tokens closest to NEEDLE by edit distance."
  (let* ((limit (or limit 2))
         (tokens (mapcar (lambda (entry) (nth 0 entry))
                         jcode-emacs-slash-commands)))
    (mapcar #'cdr
            (cl-subseq
             (sort (mapcar (lambda (token)
                             (cons (jcode-emacs-slash--distance needle token)
                                   token))
                           tokens)
                   (lambda (a b) (< (car a) (car b))))
             0 (min limit (length tokens))))))

(defun jcode-emacs-slash-completion-candidates (needle)
  "Return slash-command candidates for NEEDLE.
Exact prefixes plus fuzzy edit-distance matches are accepted."
  (let* ((needle (downcase needle))
         (empty (or (string-empty-p needle) (equal needle "/"))))
    (delq nil
          (mapcar
           (lambda (entry)
             (let ((token (nth 0 entry)))
               (when (or empty
                         (string-prefix-p needle (downcase token))
                         (<= (jcode-emacs-slash--distance needle token) 2))
                 token)))
           jcode-emacs-slash-commands))))

(defun jcode-emacs-slash--annotation (candidate)
  "Return the completion annotation for CANDIDATE."
  (let ((entry (jcode-emacs-slash-command candidate)))
    (if entry (concat "  " (nth 2 entry)) "")))

(defun jcode-emacs-slash-completion-at-point ()
  "Completion-at-point function for local slash commands."
  (let* ((line-start (line-beginning-position))
         (raw (buffer-substring-no-properties line-start (point)))
         (trimmed (string-trim-left raw)))
    (when (and (string-prefix-p "/" trimmed)
               (not (string-match-p "[ \t\n]" trimmed)))
      (let* ((leading (- (length raw) (length trimmed)))
             (start (+ line-start leading))
             (candidates (jcode-emacs-slash-completion-candidates trimmed)))
        (when candidates
          (list start (point) candidates
                :annotation-function #'jcode-emacs-slash--annotation
                :exclusive 'no))))))

(defun jcode-emacs-slash-help (&rest _)
  "Display the local slash-command index in `*jcode-slash-help*'."
  (interactive)
  (let ((buf (get-buffer-create "*jcode-slash-help*")))
    (with-current-buffer buf
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert "# jcode-emacs slash commands\n\n")
        (dolist (entry jcode-emacs-slash-commands)
          (insert (format "  %-12s %s\n" (nth 0 entry) (nth 2 entry))))
        (insert "\nType a command and press RET; TAB completes.\n"))
      (setq buffer-read-only t))
    (unless noninteractive
      (pop-to-buffer buf))
    buf))

(defun jcode-emacs-slash-model (session arg)
  "Handle `/model [ARG]' on SESSION."
  (if (and (stringp arg) (not (string-empty-p arg)))
      (jcode-emacs-set-model session arg)
    (jcode-emacs-select-model session)))

(defun jcode-emacs-slash-rename (session arg)
  "Handle `/rename [TITLE]' on SESSION."
  (jcode-emacs-rename-session session nil arg))

(defun jcode-emacs-slash-new (session arg)
  "Handle `/new [DIRECTORY]' on SESSION."
  (jcode-emacs-new-session session (and (stringp arg)
                                        (not (string-empty-p arg))
                                        arg)))

(defun jcode-emacs-slash-interrupt (session arg)
  "Handle `/interrupt CONTENT' on SESSION."
  (unless (and (stringp arg) (not (string-empty-p arg)))
    (user-error "jcode-emacs: /interrupt requires content"))
  (jcode-emacs-soft-interrupt session arg))

(defun jcode-emacs-slash-quit (session _arg)
  "Close SESSION's transcript buffer locally."
  (let ((buf (jcode-emacs--session-buffer session)))
    (if (buffer-live-p buf)
        (kill-buffer buf)
      (user-error "jcode-emacs: session has no live transcript buffer"))))

(defun jcode-emacs-slash-execute (session token &optional arg)
  "Execute local slash command TOKEN with optional ARG on SESSION."
  (let ((entry (jcode-emacs-slash-command token)))
    (unless entry
      (user-error "jcode-emacs: unknown slash command %s" token))
    (if (nth 3 entry)
        (funcall (nth 1 entry) session arg)
      (funcall (nth 1 entry) session))
    t))

(defun jcode-emacs-slash--looks-commandish-p (token)
  "Return non-nil when unknown TOKEN shares a command prefix.
This preserves the legacy behaviour of sending arbitrary `/text'
prompts, while pure gibberish such as `/zzzz' gets a did-you-mean hint."
  (let ((body (downcase (string-trim-left token "/"))))
    (and (> (length body) 0)
         (cl-some
          (lambda (entry)
            (let ((cmd (downcase (string-trim-left (nth 0 entry) "/"))))
              (string-prefix-p (substring body 0 (min 2 (length body)))
                               cmd)))
          jcode-emacs-slash-commands))))

(defun jcode-emacs-slash-did-you-mean (token)
  "Return a did-you-mean message for unknown TOKEN, or nil."
  (unless (jcode-emacs-slash--looks-commandish-p token)
    (let ((suggestions (jcode-emacs-slash-suggestions token)))
      (when suggestions
        (format "Unknown command %s; did you mean %s?"
                token (mapconcat #'identity suggestions " or "))))))

(defun jcode-emacs-slash-execute-input (session text)
  "Try to execute slash command TEXT on SESSION.
Returns `executed', `did-you-mean', or nil when TEXT is not a slash
command and should be sent normally."
  (when (string-prefix-p "/" (string-trim-left text))
    (let* ((pair (jcode-emacs-slash--token-and-arg text))
           (token (car pair))
           (arg (cdr pair)))
      (cond
       ((jcode-emacs-slash-command token)
        (jcode-emacs-slash-execute session token arg)
        'executed)
       ((jcode-emacs-slash-did-you-mean token)
        (message "%s" (jcode-emacs-slash-did-you-mean token))
        'did-you-mean)
       (t nil)))))

(provide 'jcode-emacs-slash)

;;; jcode-emacs-slash.el ends here
