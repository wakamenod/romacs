;;; romacs-agent-gnosis-mcp.el --- Shared plumbing of the Gnosis MCP tools -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; What every `gnosis_*' MCP tool shares: reading JSON arguments into
;; Lisp values, serialising results, and registering one
;; action-dispatched tool with a closed schema.  romacs-agent-gnosis.el
;; and romacs-agent-gnosis-library.el both build on it.

;;; Code:
(require 'cl-lib)
(require 'romacs-mcp)

(defun romacs-agent-gnosis--req-string (arguments name)
  "Return required string field NAME from ARGUMENTS, or signal `user-error'."
  (let ((value (romacs-mcp-arg arguments name)))
    (unless (stringp value) (user-error "%s must be a string" name))
    value))

(defun romacs-agent-gnosis--list (value predicate what)
  "Convert JSON array VALUE to a list whose elements satisfy PREDICATE.
WHAT names the field in error messages."
  (cond ((memq value '(nil :null)) nil)
        ((and (vectorp value) (cl-every predicate value)) (append value nil))
        (t (user-error "%s must be an array" what))))

(defun romacs-agent-gnosis--pos-limit (arguments)
  "Return optional positive integer `limit' from ARGUMENTS, or nil."
  (when-let* ((limit (romacs-mcp-arg arguments "limit")))
    (unless (and (integerp limit) (> limit 0)) (user-error "limit must be a positive integer"))
    limit))

(defun romacs-agent-gnosis--json (result)
  "Serialize API v1 RESULT plist to a UTF-8 JSON string."
  (decode-coding-string (json-serialize result :false-object :false :null-object nil) 'utf-8))

(defun romacs-agent-gnosis--schema (actions properties)
  "Return closed object schema for ACTIONS enum and extra PROPERTIES."
  (let ((props (apply #'romacs-mcp--object
                      "instance" (romacs-mcp--object "type" "string")
                      "action" (romacs-mcp--object "type" "string" "enum" (vconcat actions))
                      (cl-loop for (name . type) in properties
                               append (list name (romacs-mcp--object "type" type))))))
    (romacs-mcp--object "type" "object" "properties" props
                        "required" ["action"] "additionalProperties" :false)))

(defun romacs-agent-gnosis--check-action-args (tool action arguments action-args)
  "Validate ACTION for TOOL and reject keys in ARGUMENTS outside ACTION-ARGS."
  (let ((entry (or (assoc action action-args) (user-error "Unknown %s action: %s" tool action)))
        bad)
    (maphash (lambda (key _)
               (unless (or (member key '("action" "instance")) (member key (cdr entry)))
                 (push key bad)))
             arguments)
    (when bad
      (user-error "Unsupported argument%s for %s action %s: %s"
                  (if (cdr bad) "s" "") tool action (mapconcat #'identity (sort bad #'string<) ", ")))))

(defun romacs-agent-gnosis--register (name description action-args properties handler)
  "Register consolidated Gnosis MCP tool NAME with ACTION-ARGS and HANDLER.
ACTION-ARGS maps each action name to its list of allowed argument keys."
  (romacs-mcp-register-tool
   name description (romacs-agent-gnosis--schema (mapcar #'car action-args) properties)
   (lambda (arguments)
     (romacs-mcp--instance arguments)
     (let ((action (romacs-agent-gnosis--req-string arguments "action")))
       (romacs-agent-gnosis--check-action-args name action arguments action-args)
       (let ((value (funcall handler action arguments)))
         (if (stringp value) value (romacs-agent-gnosis--json value)))))))

(provide 'romacs-agent-gnosis-mcp)
;;; romacs-agent-gnosis-mcp.el ends here
