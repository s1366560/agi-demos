/**
 * InlineHITLCard - Human-in-the-Loop inline card component
 *
 * Renders HITL requests directly in the message timeline as interactive cards.
 * Unified styling with MessageBubble components for consistent UX.
 *
 * Supports 4 HITL types:
 * - Clarification: Multiple choice or custom input questions
 * - Decision: Detailed options with risks, time estimates, cost
 * - EnvVar: Environment variable input forms
 * - Permission: Tool permission requests
 */

import React, { memo, useState, useCallback, useEffect, useMemo } from "react";

import { useTranslation } from "react-i18next";

import { Input, Form, message } from "antd";
import {
  HelpCircle,
  GitBranch,
  Key,
  Shield,
  Clock,
  CheckCircle2,
  AlertTriangle,
  ChevronDown,
  ChevronUp,
  Wrench,
  DollarSign,
} from "lucide-react";

import {
  decodeEnvVarRequestedEventData,
  decodeHtmlEntities,
} from "./hitlEnvVarDisplay";
import {
  getOptionDescriptionText,
  getOptionLabelText,
  getOptionRiskList,
} from "./hitlOptionDisplay";

import {
  Button as LazyButton,
  Progress as LazyProgress,
  Tag as LazyTag,
} from "antd";

import type {
  ClarificationAskedEventData,
  DecisionAskedEventData,
  EnvVarRequestedEventData,
  PermissionAskedEventData,
} from "@memstack/agent-page-adapter";
import type {
  HITLType,
  HITLResponseData,
  ClarificationResponseData,
  DecisionResponseData,
  EnvVarResponseData,
  PermissionResponseData,
} from "@memstack/agent-page-adapter";

// =============================================================================
// Types
// =============================================================================

export interface InlineHITLCardProps {
  /** HITL type */
  hitlType: HITLType;
  /** Request ID for submission */
  requestId: string;
  /** Clarification data (if type is clarification) */
  clarificationData?: ClarificationAskedEventData | undefined;
  /** Decision data (if type is decision) */
  decisionData?: DecisionAskedEventData | undefined;
  /** EnvVar data (if type is env_var) */
  envVarData?: EnvVarRequestedEventData | undefined;
  /** Permission data (if type is permission) */
  permissionData?: PermissionAskedEventData | undefined;
  /** Whether already answered */
  isAnswered?: boolean | undefined;
  /** The answer that was provided (for answered state) */
  answeredValue?: string | undefined;
  /** Structured permission verdict; avoids matching localized answeredValue text */
  answeredGranted?: boolean | undefined;
  /** Created timestamp */
  createdAt?: string | undefined;
  /** Expires timestamp */
  expiresAt?: string | undefined;
  /** Timeout in seconds */
  timeoutSeconds?: number | undefined;
}

// =============================================================================
// Utilities
// =============================================================================

const getHITLIcon = (type: HITLType) => {
  switch (type) {
    case "clarification":
      return <HelpCircle className="w-4 h-4" />;
    case "decision":
      return <GitBranch className="w-4 h-4" />;
    case "env_var":
      return <Key className="w-4 h-4" />;
    case "permission":
      return <Shield className="w-4 h-4" />;
    default:
      return <HelpCircle className="w-4 h-4" />;
  }
};

const getHITLTitleKey = (type: HITLType): { key: string; fallback: string } => {
  switch (type) {
    case "clarification":
      return {
        key: "agent.hitl.title.clarification",
        fallback: "Needs clarification",
      };
    case "decision":
      return { key: "agent.hitl.title.decision", fallback: "Needs decision" };
    case "env_var":
      return {
        key: "agent.hitl.title.env_var",
        fallback: "Needs configuration",
      };
    case "permission":
      return {
        key: "agent.hitl.title.permission",
        fallback: "Needs permission",
      };
    default:
      return {
        key: "agent.hitl.title.input_required",
        fallback: "User input required",
      };
  }
};

const getHITLColor = (type: HITLType) => {
  switch (type) {
    case "clarification":
      return "blue";
    case "decision":
      return "orange";
    case "env_var":
      return "purple";
    case "permission":
      return "red";
    default:
      return "blue";
  }
};

// Get background class for card (unified with ToolExecution/WorkPlan style)
const getHITLBackgroundClass = (type: HITLType) => {
  switch (type) {
    case "clarification":
      return "bg-white dark:bg-slate-950 border-slate-200 dark:border-slate-800";
    case "decision":
      return "bg-white dark:bg-slate-950 border-slate-200 dark:border-slate-800";
    case "env_var":
      return "bg-white dark:bg-slate-950 border-slate-200 dark:border-slate-800";
    case "permission":
      return "bg-white dark:bg-slate-950 border-slate-200 dark:border-slate-800";
    default:
      return "bg-white dark:bg-slate-950 border-slate-200 dark:border-slate-800";
  }
};

// Get header background class
const getHITLHeaderBgClass = (type: HITLType) => {
  switch (type) {
    case "clarification":
      return "bg-slate-50/80 dark:bg-slate-900/80 border-slate-200 dark:border-slate-800";
    case "decision":
      return "bg-slate-50/80 dark:bg-slate-900/80 border-slate-200 dark:border-slate-800";
    case "env_var":
      return "bg-slate-50/80 dark:bg-slate-900/80 border-slate-200 dark:border-slate-800";
    case "permission":
      return "bg-slate-50/80 dark:bg-slate-900/80 border-slate-200 dark:border-slate-800";
    default:
      return "bg-slate-50/80 dark:bg-slate-900/80 border-slate-200 dark:border-slate-800";
  }
};

// Get icon background class
const getHITLIconBgClass = (type: HITLType) => {
  switch (type) {
    case "clarification":
      return "bg-blue-50 dark:bg-blue-950/40";
    case "decision":
      return "bg-amber-50 dark:bg-amber-950/40";
    case "env_var":
      return "bg-violet-50 dark:bg-violet-950/40";
    case "permission":
      return "bg-rose-50 dark:bg-rose-950/40";
    default:
      return "bg-blue-50 dark:bg-blue-950/40";
  }
};

// Get icon color class
const getHITLIconColorClass = (type: HITLType) => {
  switch (type) {
    case "clarification":
      return "text-blue-600 dark:text-blue-400";
    case "decision":
      return "text-amber-600 dark:text-amber-400";
    case "env_var":
      return "text-violet-600 dark:text-violet-400";
    case "permission":
      return "text-rose-600 dark:text-rose-400";
    default:
      return "text-blue-600 dark:text-blue-400";
  }
};

const RadioIndicator: React.FC<{
  checked: boolean;
  tone?: "blue" | "amber";
  className?: string;
}> = ({ checked, tone = "blue", className = "" }) => {
  const activeClass =
    tone === "amber"
      ? "border-amber-500 bg-amber-500"
      : "border-blue-500 bg-blue-500";

  return (
    <span
      aria-hidden="true"
      className={`w-4 h-4 rounded-full border-2 flex-shrink-0 flex items-center justify-center ${
        checked ? activeClass : "border-slate-300 dark:border-slate-600"
      } ${className}`}
    >
      {checked && <span className="w-1.5 h-1.5 rounded-full bg-white" />}
    </span>
  );
};

const CheckboxIndicator: React.FC<{ checked: boolean; className?: string }> = ({
  checked,
  className = "",
}) => (
  <span
    aria-hidden="true"
    className={`w-5 h-5 rounded-md border-2 flex-shrink-0 flex items-center justify-center ${
      checked
        ? "border-amber-500 bg-amber-500"
        : "border-slate-300 dark:border-slate-600"
    } ${className}`}
  >
    {checked && <span className="w-2 h-2 rounded-sm bg-white" />}
  </span>
);

const formatTimeAgoKey = (
  timestamp: string,
): {
  key: string;
  fallback: string;
  params?: Record<string, number>;
} | null => {
  const now = Date.now();
  const time = new Date(timestamp).getTime();
  if (!Number.isFinite(time)) return null;
  const diff = Math.floor((now - time) / 1000);

  if (diff < 60)
    return { key: "agent.hitl.time.just_now", fallback: "just now" };
  if (diff < 3600)
    return {
      key: "agent.hitl.time.minutes_ago",
      fallback: "{{count}} minutes ago",
      params: { count: Math.floor(diff / 60) },
    };
  if (diff < 86400)
    return {
      key: "agent.hitl.time.hours_ago",
      fallback: "{{count}} hours ago",
      params: { count: Math.floor(diff / 3600) },
    };
  return {
    key: "agent.hitl.time.days_ago",
    fallback: "{{count}} days ago",
    params: { count: Math.floor(diff / 86400) },
  };
};

const cleanDisplayText = (value: string | undefined | null): string =>
  (decodeHtmlEntities(value) ?? "").trim();

// =============================================================================
// Sub-Components
// =============================================================================

/** Countdown timer display - Unified with MessageBubble style */
const CountdownTimer: React.FC<{
  expiresAt?: string | undefined;
  timeoutSeconds?: number | undefined;
  color?: string | undefined;
}> = memo(({ expiresAt, timeoutSeconds = 300, color = "blue" }) => {
  // Calculate initial remaining time
  const calculateRemaining = useCallback((): number | null => {
    if (!expiresAt) return null;
    const now = Date.now();
    const expires = new Date(expiresAt).getTime();
    return Math.max(0, Math.floor((expires - now) / 1000));
  }, [expiresAt]);

  const [remaining, setRemaining] = useState<number | null>(calculateRemaining);

  const themeColors = {
    info: "var(--color-info, #2563eb)",
    warning: "var(--color-warning, #d97706)",
    purple: "var(--color-tile-purple, #7c3aed)",
    error: "var(--color-error, #dc2626)",
  };

  useEffect(() => {
    if (!expiresAt) {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- legitimate timer sync pattern
      setRemaining(null);
      return;
    }

    const interval = setInterval(() => {
      setRemaining(calculateRemaining());
    }, 1000);
    return () => {
      clearInterval(interval);
    };
  }, [expiresAt, calculateRemaining]);

  if (remaining === null) return null;

  const minutes = Math.floor(remaining / 60);
  const seconds = remaining % 60;
  const progressPercent = Math.max(0, (remaining / timeoutSeconds) * 100);
  const isUrgent = remaining < 60;

  const strokeColorMap: Record<string, string> = {
    blue: themeColors.info,
    orange: themeColors.warning,
    purple: themeColors.purple,
    red: themeColors.error,
  };

  return (
    <div className="flex items-center gap-2">
      <Clock
        className={`w-3.5 h-3.5 ${isUrgent ? "text-rose-500" : "text-slate-400"}`}
      />
      <span
        className={`text-xs font-mono ${isUrgent ? "text-rose-500 font-medium" : "text-slate-500"}`}
      >
        {minutes}:{seconds.toString().padStart(2, "0")}
      </span>
      <LazyProgress
        percent={progressPercent}
        size="small"
        showInfo={false}
        strokeColor={
          isUrgent
            ? themeColors.error
            : strokeColorMap[color] || themeColors.info
        }
        className="w-14"
      />
    </div>
  );
});
CountdownTimer.displayName = "CountdownTimer";

/** Clarification card content - Supports both active and answered states */
const ClarificationContent: React.FC<{
  data: ClarificationAskedEventData;
  onSubmit: (response: HITLResponseData) => void;
  isSubmitting: boolean;
  isAnswered?: boolean | undefined;
  answeredValue?: string | undefined;
}> = memo(({ data, onSubmit, isSubmitting, isAnswered, answeredValue }) => {
  const { t } = useTranslation();
  const [selected, setSelected] = useState<string | null>(
    isAnswered ? answeredValue || null : null,
  );
  const [customInput, setCustomInput] = useState("");

  const options = Array.isArray(data.options) ? data.options : [];
  const hasOptions = options.length > 0;
  const question = cleanDisplayText(data.question);

  const handleSubmit = useCallback(() => {
    if (!hasOptions && data.allow_custom && customInput.trim()) {
      onSubmit({ answer: customInput.trim() });
    } else if (selected === "__custom__" && data.allow_custom) {
      if (customInput.trim()) {
        onSubmit({ answer: customInput.trim() });
      }
    } else if (selected) {
      onSubmit({ answer: selected });
    }
  }, [selected, customInput, data.allow_custom, hasOptions, onSubmit]);

  const isDisabled = hasOptions
    ? !selected || (selected === "__custom__" && !customInput.trim())
    : !customInput.trim();

  return (
    <div className="space-y-3">
      <p className="text-sm leading-6 text-slate-700 dark:text-slate-300">
        {question}
      </p>

      <div className="flex flex-col gap-2 w-full">
        {hasOptions ? (
          <>
            {options.map((option, idx) => {
              const optionKey = option.id || `option-${String(idx)}`;
              const isSelected = isAnswered
                ? answeredValue === option.id
                : selected === option.id;
              const optionLabel = cleanDisplayText(
                getOptionLabelText(option.label) ?? option.id,
              );
              const optionDescription = cleanDisplayText(
                getOptionDescriptionText(option.description),
              );
              return (
                <button
                  type="button"
                  key={optionKey}
                  className={`p-3 rounded-md border transition-[color,background-color,border-color,box-shadow,opacity] duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/30 focus-visible:ring-offset-1 text-left w-full ${
                    isSelected
                      ? "border-blue-300 bg-blue-50/70 dark:bg-blue-950/30"
                      : isAnswered
                        ? "border-slate-100 dark:border-slate-800 opacity-60"
                        : "border-slate-200 dark:border-slate-700 hover:border-blue-300 dark:hover:border-blue-700 cursor-pointer"
                  }`}
                  onClick={
                    !isAnswered
                      ? () => {
                          setSelected(option.id);
                        }
                      : undefined
                  }
                  disabled={isAnswered}
                >
                  <div className="flex items-center gap-2">
                    {isAnswered ? (
                      isSelected ? (
                        <CheckCircle2 className="w-4 h-4 text-blue-500 flex-shrink-0" />
                      ) : (
                        <div className="w-4 h-4 rounded-full border-2 border-slate-300 dark:border-slate-600 flex-shrink-0" />
                      )
                    ) : (
                      <RadioIndicator checked={isSelected} />
                    )}
                    <span
                      className={`font-medium text-sm ${
                        isSelected
                          ? "text-slate-800 dark:text-slate-200"
                          : "text-slate-600 dark:text-slate-400"
                      }`}
                    >
                      {optionLabel}
                    </span>
                    {option.recommended && !isAnswered && (
                      <LazyTag color="green" className="text-xs">
                        {t("agent.hitl.tag.recommended", "Recommended")}
                      </LazyTag>
                    )}
                    {isSelected && isAnswered && (
                      <LazyTag color="blue" className="text-xs ml-auto">
                        {t("agent.hitl.tag.selected", "Selected")}
                      </LazyTag>
                    )}
                  </div>
                  {optionDescription ? (
                    <p
                      className={`text-xs ml-6 mt-1 leading-relaxed ${
                        isSelected
                          ? "text-slate-500 dark:text-slate-400"
                          : "text-content-tertiary"
                      }`}
                    >
                      {optionDescription}
                    </p>
                  ) : null}
                </button>
              );
            })}
            {data.allow_custom && !isAnswered && (
              <button
                type="button"
                aria-label={t(
                  "agent.hitl.option.custom_answer",
                  "Custom answer",
                )}
                title={t("agent.hitl.option.custom_answer", "Custom answer")}
                className={`p-3 rounded-md border cursor-pointer transition-[color,background-color,border-color,box-shadow,opacity] duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/30 focus-visible:ring-offset-1 text-left w-full ${
                  selected === "__custom__"
                    ? "border-blue-300 bg-blue-50/70 dark:bg-blue-950/30"
                    : "border-slate-200 dark:border-slate-700 hover:border-blue-300 dark:hover:border-blue-700"
                }`}
                onClick={() => {
                  setSelected("__custom__");
                }}
              >
                <span className="flex items-center gap-2">
                  <RadioIndicator checked={selected === "__custom__"} />
                  <span className="font-medium text-sm text-slate-800 dark:text-slate-200">
                    {t("agent.hitl.option.custom_answer", "Custom answer")}
                  </span>
                </span>
              </button>
            )}
          </>
        ) : data.allow_custom ? (
          <p className="text-sm text-slate-500 dark:text-slate-400">
            {t(
              "agent.hitl.none.no_preset_answer",
              "No preset options - enter your answer below",
            )}
          </p>
        ) : (
          <p className="text-sm text-content-tertiary">
            {t("agent.hitl.none.no_options", "No options available")}
          </p>
        )}
      </div>

      {!isAnswered &&
        data.allow_custom &&
        (selected === "__custom__" || !hasOptions) && (
          <Input.TextArea
            value={customInput}
            onChange={(e) => {
              setCustomInput(e.target.value);
            }}
            placeholder={t(
              "agent.hitl.placeholder.enter_answer",
              "Enter your answer…",
            )}
            rows={3}
            className="mt-2 rounded-md"
          />
        )}

      {!isAnswered && (
        <div className="flex justify-end pt-2">
          <LazyButton
            type="primary"
            onClick={handleSubmit}
            disabled={isDisabled}
            loading={isSubmitting}
            size="middle"
            className="rounded-lg"
          >
            {t("agent.hitl.button.confirm", "Confirm")}
          </LazyButton>
        </div>
      )}
    </div>
  );
});
ClarificationContent.displayName = "ClarificationContent";

/** Decision card content - Supports both active and answered states */
const DecisionContent: React.FC<{
  data: DecisionAskedEventData;
  onSubmit: (response: HITLResponseData) => void;
  isSubmitting: boolean;
  isAnswered?: boolean | undefined;
  answeredValue?: string | undefined;
}> = memo(({ data, onSubmit, isSubmitting, isAnswered, answeredValue }) => {
  const { t } = useTranslation();
  const [selected, setSelected] = useState<string | null>(
    isAnswered ? answeredValue || null : data.default_option || null,
  );
  const [selectedMultiple, setSelectedMultiple] = useState<string[]>([]);
  const [customInput, setCustomInput] = useState("");
  const [expanded, setExpanded] = useState<string | null>(null);

  const isMultiSelect = data.selection_mode === "multiple";
  const options = data.options;
  const hasOptions = options.length > 0;
  const question = cleanDisplayText(data.question);

  const toggleMultiSelect = useCallback(
    (optionId: string) => {
      setSelectedMultiple((prev) => {
        if (prev.includes(optionId)) {
          return prev.filter((id) => id !== optionId);
        }
        const max = data.max_selections;
        if (max && prev.length >= max) {
          void message.warning(
            t(
              "agent.hitl.multiselect.limitReached",
              "You can only select up to {{max}} items",
              {
                max,
              },
            ),
          );
          return prev;
        }
        return [...prev, optionId];
      });
    },
    [data.max_selections, t],
  );

  const handleSubmit = useCallback(() => {
    if (!hasOptions && data.allow_custom && customInput.trim()) {
      onSubmit({ decision: customInput.trim() });
    } else if (selected === "__custom__" && data.allow_custom) {
      if (customInput.trim()) {
        onSubmit({ decision: customInput.trim() });
      }
    } else if (isMultiSelect) {
      if (selectedMultiple.length > 0) {
        onSubmit({ decision: selectedMultiple });
      }
    } else if (selected) {
      onSubmit({ decision: selected });
    }
  }, [
    selected,
    selectedMultiple,
    customInput,
    data.allow_custom,
    hasOptions,
    isMultiSelect,
    onSubmit,
  ]);

  const isDisabled = (() => {
    if (!hasOptions) return !customInput.trim();
    if (isMultiSelect) return selectedMultiple.length === 0;
    if (selected === "__custom__") return !customInput.trim();
    return !selected;
  })();

  return (
    <div className="space-y-3">
      <p className="text-sm leading-6 text-slate-700 dark:text-slate-300">
        {question}
      </p>

      {isMultiSelect && !isAnswered && (
        <p className="text-xs text-slate-500 dark:text-slate-400">
          {data.max_selections
            ? t(
                "agent.hitl.multiselect.limit",
                "You may select up to {{max}} items",
                {
                  max: data.max_selections,
                },
              )
            : t(
                "agent.hitl.multiselect.unlimited",
                "Select one or more options",
              )}
        </p>
      )}

      <div className="space-y-2">
        {hasOptions ? (
          <>
            {options.map((option, idx) => {
              const optionKey = option.id || `option-${String(idx)}`;
              const isSelectedSingle = isAnswered
                ? answeredValue === option.id
                : selected === option.id;
              const isSelectedMulti = selectedMultiple.includes(option.id);
              const isOptionSelected = isMultiSelect
                ? isSelectedMulti
                : isSelectedSingle;
              const isExpanded = expanded === option.id;
              const optionLabel = cleanDisplayText(
                getOptionLabelText(option.label) ?? option.id,
              );
              const optionRisks = getOptionRiskList(option.risks).map(
                cleanDisplayText,
              );
              const optionDescription = cleanDisplayText(
                getOptionDescriptionText(option.description),
              );
              const hasDetails =
                !isAnswered &&
                (option.estimated_time ||
                  option.estimated_cost ||
                  optionRisks.length);

              return (
                <div
                  key={optionKey}
                  className={`
                    rounded-md transition-[color,background-color,border-color,box-shadow,opacity] duration-150 border text-left w-full
                    ${
                      isOptionSelected
                        ? "border-amber-300 bg-amber-50/70 dark:bg-amber-950/30 shadow-sm"
                        : isAnswered
                          ? "border-slate-100 dark:border-slate-800 opacity-60"
                          : "border-slate-200 dark:border-slate-700 hover:border-amber-300 dark:hover:border-amber-700"
                    }
                  `}
                >
                  <button
                    type="button"
                    className="w-full p-3 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/30 focus-visible:ring-offset-1 rounded-md cursor-pointer disabled:cursor-default"
                    onClick={
                      !isAnswered
                        ? () => {
                            if (isMultiSelect) {
                              toggleMultiSelect(option.id);
                            } else {
                              setSelected(option.id);
                            }
                          }
                        : undefined
                    }
                    disabled={isAnswered}
                  >
                    <div className="flex items-start gap-3">
                      {isAnswered ? (
                        isOptionSelected ? (
                          <CheckCircle2 className="w-5 h-5 text-amber-500 flex-shrink-0 mt-0.5" />
                        ) : (
                          <div className="w-5 h-5 rounded-full border-2 border-slate-300 dark:border-slate-600 flex-shrink-0 mt-0.5" />
                        )
                      ) : isMultiSelect ? (
                        <CheckboxIndicator
                          checked={isSelectedMulti}
                          className="mt-0.5"
                        />
                      ) : (
                        <RadioIndicator
                          checked={isOptionSelected}
                          tone="amber"
                          className="mt-0.5 w-5 h-5"
                        />
                      )}
                      <div className="flex-1 min-w-0">
                        <div className="flex items-center gap-2 flex-wrap">
                          <span
                            className={`font-medium text-sm ${
                              isOptionSelected
                                ? "text-slate-800 dark:text-slate-200"
                                : "text-slate-600 dark:text-slate-400"
                            }`}
                          >
                            {optionLabel}
                          </span>
                          {option.recommended && !isAnswered && (
                            <LazyTag color="green" className="text-xs">
                              {t("agent.hitl.tag.recommended", "Recommended")}
                            </LazyTag>
                          )}
                          {isOptionSelected && isAnswered && (
                            <LazyTag color="amber" className="text-xs ml-auto">
                              {t("agent.hitl.tag.selected", "Selected")}
                            </LazyTag>
                          )}
                          {!isOptionSelected &&
                            optionRisks.length > 0 &&
                            !isAnswered && (
                              <LazyTag color="orange" className="text-xs">
                                <AlertTriangle className="w-3 h-3 mr-1" />
                                {t("agent.hitl.tag.has_risks", "Has risks")}
                              </LazyTag>
                            )}
                        </div>
                        {optionDescription ? (
                          <p
                            className={`text-xs mt-1.5 leading-relaxed ${
                              isOptionSelected
                                ? "text-slate-500 dark:text-slate-400"
                                : "text-content-tertiary"
                            }`}
                          >
                            {optionDescription}
                          </p>
                        ) : null}

                        {/* Metadata row - only show when not answered */}
                        {!isAnswered &&
                          (option.estimated_time || option.estimated_cost) && (
                            <div className="flex items-center gap-4 mt-3 text-xs text-slate-500 dark:text-slate-400">
                              {option.estimated_time && (
                                <span className="flex items-center gap-1.5 px-2 py-1 bg-slate-100 dark:bg-slate-800 rounded-md">
                                  <Clock className="w-3 h-3" />
                                  {option.estimated_time}
                                </span>
                              )}
                              {option.estimated_cost && (
                                <span className="flex items-center gap-1.5 px-2 py-1 bg-slate-100 dark:bg-slate-800 rounded-md">
                                  <DollarSign size={14} className="inline" />{" "}
                                  {option.estimated_cost}
                                </span>
                              )}
                            </div>
                          )}
                      </div>
                    </div>
                  </button>

                  {/* Expandable risks - only show when not answered */}
                  {hasDetails && (
                    <div className="px-4 pb-4 -mt-1">
                      <button
                        type="button"
                        className="flex items-center gap-1 text-xs text-slate-400 hover:text-slate-600 dark:hover:text-slate-300 transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50 focus-visible:ring-offset-1 rounded"
                        onClick={() => {
                          setExpanded(isExpanded ? null : option.id);
                        }}
                      >
                        {isExpanded ? (
                          <ChevronUp className="w-3.5 h-3.5" />
                        ) : (
                          <ChevronDown className="w-3.5 h-3.5" />
                        )}
                        {isExpanded
                          ? t("agent.hitl.action.hide_details", "Hide details")
                          : t("agent.hitl.action.view_details", "View details")}
                      </button>
                    </div>
                  )}

                  {isExpanded && optionRisks.length > 0 && (
                    <div className="px-4 pb-4">
                      <div className="p-3 bg-amber-50 dark:bg-amber-950/30 rounded-md border border-amber-200 dark:border-amber-800/50">
                        <p className="font-medium text-amber-700 dark:text-amber-400 mb-2 text-xs flex items-center gap-1">
                          <AlertTriangle className="w-3 h-3" />
                          {t(
                            "agent.hitl.section.risk_warning_title",
                            "Risk notice",
                          )}
                        </p>
                        <ul className="list-disc list-inside text-amber-600 dark:text-amber-300 space-y-1 text-xs">
                          {optionRisks.map((risk, rIdx) => (
                            <li key={rIdx}>{risk}</li>
                          ))}
                        </ul>
                      </div>
                    </div>
                  )}
                </div>
              );
            })}
            {data.allow_custom && !isAnswered && !isMultiSelect && (
              <button
                type="button"
                aria-label={t(
                  "agent.hitl.option.custom_decision",
                  "Custom decision",
                )}
                title={t(
                  "agent.hitl.option.custom_decision",
                  "Custom decision",
                )}
                className={`p-3 rounded-md border cursor-pointer transition-[color,background-color,border-color,box-shadow,opacity] duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/30 focus-visible:ring-offset-1 text-left w-full ${
                  selected === "__custom__"
                    ? "border-amber-300 bg-amber-50/70 dark:bg-amber-950/30"
                    : "border-slate-200 dark:border-slate-700 hover:border-amber-300 dark:hover:border-amber-700"
                }`}
                onClick={() => {
                  setSelected("__custom__");
                }}
              >
                <span className="flex items-center gap-2">
                  <RadioIndicator
                    checked={selected === "__custom__"}
                    tone="amber"
                  />
                  <span className="font-medium text-sm text-slate-800 dark:text-slate-200">
                    {t("agent.hitl.option.custom_decision", "Custom decision")}
                  </span>
                </span>
              </button>
            )}
          </>
        ) : data.allow_custom ? (
          <p className="text-sm text-slate-500 dark:text-slate-400">
            {t(
              "agent.hitl.none.no_preset_decision",
              "No preset options - enter your decision below",
            )}
          </p>
        ) : (
          <p className="text-sm text-content-tertiary">
            {t("agent.hitl.none.no_options", "No options available")}
          </p>
        )}
      </div>

      {!isAnswered &&
        data.allow_custom &&
        (selected === "__custom__" || !hasOptions) &&
        !isMultiSelect && (
          <Input.TextArea
            value={customInput}
            onChange={(e) => {
              setCustomInput(e.target.value);
            }}
            placeholder={t(
              "agent.hitl.placeholder.enter_decision",
              "Enter your decision…",
            )}
            rows={3}
            className="mt-2 rounded-md"
          />
        )}

      {!isAnswered && (
        <div className="flex justify-end pt-2">
          <LazyButton
            type="primary"
            onClick={handleSubmit}
            disabled={isDisabled}
            loading={isSubmitting}
            size="middle"
            className="rounded-lg"
          >
            {t("agent.hitl.button.confirm_choice", "Confirm choice")}
          </LazyButton>
        </div>
      )}
    </div>
  );
});
DecisionContent.displayName = "DecisionContent";

/** EnvVar card content - Supports both active and answered states */
const EnvVarContent: React.FC<{
  data: EnvVarRequestedEventData;
  onSubmit: (response: HITLResponseData) => void;
  isSubmitting: boolean;
  isAnswered?: boolean | undefined;
}> = memo(({ data, onSubmit, isSubmitting, isAnswered }) => {
  const { t } = useTranslation();
  const [form] = Form.useForm<Record<string, string>>();
  const [saveForLater, setSaveForLater] = useState(true);
  const decodedData = useMemo(
    () => decodeEnvVarRequestedEventData(data),
    [data],
  );
  const displayMessage = cleanDisplayText(decodedData.message);
  const displayToolName = cleanDisplayText(decodedData.tool_name);

  const handleSubmit = useCallback(async () => {
    try {
      const values = await form.validateFields();
      onSubmit({ values, save: saveForLater });
    } catch {
      // Validation failed
    }
  }, [form, saveForLater, onSubmit]);

  return (
    <div className="space-y-3">
      {displayMessage && (
        <p className="text-sm leading-6 text-slate-700 dark:text-slate-300">
          {displayMessage}
        </p>
      )}

      <div className="text-xs text-slate-500 dark:text-slate-400 flex items-center gap-2 px-3 py-2 bg-slate-50 dark:bg-slate-900 rounded-md border border-slate-200 dark:border-slate-800">
        <Wrench className="w-3.5 h-3.5" />
        <span>
          {t("agent.hitl.label.tool", "Tool: {{toolName}}", {
            toolName: displayToolName,
          })}
        </span>
      </div>

      {!isAnswered ? (
        <Form form={form} layout="vertical" size="middle">
          {decodedData.fields.length > 0 ? (
            decodedData.fields.map((field) => {
              const label = cleanDisplayText(field.label);
              const description = cleanDisplayText(field.description);
              const placeholder = cleanDisplayText(field.placeholder);

              return (
                <Form.Item
                  key={field.name}
                  name={field.name}
                  label={
                    <span className="text-sm font-medium text-slate-700 dark:text-slate-300">
                      {label}
                      {field.required && (
                        <span className="text-rose-500 ml-1">*</span>
                      )}
                    </span>
                  }
                  rules={
                    field.required
                      ? [
                          {
                            required: true,
                            message: t(
                              "agent.hitl.validation.enter_field",
                              "Please enter {{field}}",
                              {
                                field: label,
                              },
                            ),
                          },
                        ]
                      : []
                  }
                  tooltip={description || undefined}
                  initialValue={field.default_value}
                >
                  {field.input_type === "password" ? (
                    <Input.Password
                      placeholder={
                        placeholder ||
                        t(
                          "agent.hitl.validation.enter_field",
                          "Please enter {{field}}",
                          {
                            field: label,
                          },
                        )
                      }
                      autoComplete="new-password"
                      className="rounded-md"
                    />
                  ) : field.input_type === "textarea" ? (
                    <Input.TextArea
                      placeholder={
                        placeholder ||
                        t(
                          "agent.hitl.validation.enter_field",
                          "Please enter {{field}}",
                          {
                            field: label,
                          },
                        )
                      }
                      rows={3}
                      autoComplete="off"
                      className="rounded-md"
                    />
                  ) : (
                    <Input
                      placeholder={
                        placeholder ||
                        t(
                          "agent.hitl.validation.enter_field",
                          "Please enter {{field}}",
                          {
                            field: label,
                          },
                        )
                      }
                      autoComplete="off"
                      className="rounded-md"
                    />
                  )}
                </Form.Item>
              );
            })
          ) : (
            <div className="text-sm text-slate-500 dark:text-slate-400 py-4 text-center">
              {t(
                "agent.hitl.none.no_env_vars",
                "No environment variables required",
              )}
            </div>
          )}
        </Form>
      ) : (
        <div className="p-3 rounded-md border border-emerald-200 bg-emerald-50/70 dark:border-emerald-800/50 dark:bg-emerald-950/30">
          <div className="flex items-center gap-2">
            <CheckCircle2 className="w-4 h-4 text-green-500" />
            <span className="font-medium text-sm text-slate-800 dark:text-slate-200">
              {t("agent.hitl.status.configured", "Configured")}
            </span>
            <LazyTag color="green" className="text-xs">
              {t("agent.hitl.status.completed", "Completed")}
            </LazyTag>
          </div>
          <p className="text-xs text-slate-500 dark:text-slate-400 mt-1 ml-6">
            {decodedData.fields
              .map((f) => cleanDisplayText(f.label))
              .join(", ") ||
              t(
                "agent.hitl.placeholder.env_vars_fallback",
                "Environment variables",
              )}
          </p>
        </div>
      )}

      {!isAnswered && (
        <div className="flex items-center justify-between pt-2">
          <label className="flex items-center gap-2 text-sm text-slate-500 dark:text-slate-400 cursor-pointer hover:text-slate-700 dark:hover:text-slate-200 transition-colors">
            <input
              type="checkbox"
              checked={saveForLater}
              onChange={(e) => {
                setSaveForLater(e.target.checked);
              }}
              className="rounded w-4 h-4 accent-violet-500"
            />
            <span>
              {t(
                "agent.hitl.save_for_later",
                "Save configuration for next time",
              )}
            </span>
          </label>
          <LazyButton
            type="primary"
            onClick={handleSubmit}
            loading={isSubmitting}
            size="middle"
            className="rounded-lg"
          >
            {t("agent.hitl.button.submit", "Submit")}
          </LazyButton>
        </div>
      )}
    </div>
  );
});
EnvVarContent.displayName = "EnvVarContent";

/** Permission card content - Supports both active and answered states */
const PermissionContent: React.FC<{
  data: PermissionAskedEventData;
  onSubmit: (response: HITLResponseData) => void;
  isSubmitting: boolean;
  isAnswered?: boolean | undefined;
  answeredValue?: string | undefined;
  answeredGranted?: boolean | undefined;
}> = memo(
  ({
    data,
    onSubmit,
    isSubmitting,
    isAnswered,
    answeredValue,
    answeredGranted,
  }) => {
    const { t } = useTranslation();
    const [remember, setRemember] = useState(false);

    const riskConfig = {
      low: {
        color: "green",
        bgClass: "bg-emerald-50 dark:bg-emerald-900/20",
        borderClass: "border-emerald-200 dark:border-emerald-800/50",
        textClass: "text-emerald-700 dark:text-emerald-400",
      },
      medium: {
        color: "orange",
        bgClass: "bg-amber-50 dark:bg-amber-900/20",
        borderClass: "border-amber-200 dark:border-amber-800/50",
        textClass: "text-amber-700 dark:text-amber-400",
      },
      high: {
        color: "red",
        bgClass: "bg-rose-50 dark:bg-rose-900/20",
        borderClass: "border-rose-200 dark:border-rose-800/50",
        textClass: "text-rose-700 dark:text-rose-400",
      },
    } as const;

    const risk = data.risk_level ? riskConfig[data.risk_level] : null;
    const toolName = cleanDisplayText(data.tool_name);
    const description = cleanDisplayText(data.description);

    // Prefer the structured verdict; the raw action strings are only a fallback
    // for the local submit path which stores 'allow'/'deny' before any event
    // round-trip. Never match localized display text here.
    const wasGranted =
      isAnswered &&
      (answeredGranted ??
        (answeredValue === "allow" || answeredValue === "Granted"));

    return (
      <div className="space-y-3">
        <div className="flex items-center gap-3">
          <div className="w-8 h-8 rounded-md bg-rose-50 dark:bg-rose-950/40 flex items-center justify-center">
            <Shield className="w-4 h-4 text-rose-600 dark:text-rose-400" />
          </div>
          <div className="flex-1">
            <span className="text-sm font-medium text-slate-800 dark:text-slate-200">
              {toolName}
            </span>
          </div>
          {isAnswered ? (
            <LazyTag color={wasGranted ? "green" : "red"} className="text-xs">
              {wasGranted
                ? t("agent.hitl.permission.granted", "Granted")
                : t("agent.hitl.permission.denied", "Denied")}
            </LazyTag>
          ) : data.risk_level ? (
            <LazyTag
              {...(risk ? { color: risk.color } : {})}
              className="text-xs"
            >
              {t("agent.hitl.risk.label", "Risk")}:{" "}
              {data.risk_level === "low"
                ? t("agent.hitl.risk.level.low", "low")
                : data.risk_level === "medium"
                  ? t("agent.hitl.risk.level.medium", "medium")
                  : t("agent.hitl.risk.level.high", "high")}
            </LazyTag>
          ) : null}
        </div>

        {risk && !isAnswered && (
          <div
            className={`p-3 rounded-md border ${risk.bgClass} ${risk.borderClass}`}
          >
            <p className={`text-sm ${risk.textClass} flex items-center gap-2`}>
              <AlertTriangle className="w-4 h-4" />
              <span className="font-medium">
                {data.risk_level === "high"
                  ? t("agent.hitl.risk.message.high", "High risk operation")
                  : data.risk_level === "medium"
                    ? t(
                        "agent.hitl.risk.message.medium",
                        "Medium risk operation",
                      )
                    : t("agent.hitl.risk.message.low", "Low risk operation")}
              </span>
            </p>
          </div>
        )}

        {description && (
          <p className="text-sm leading-6 text-slate-700 dark:text-slate-300">
            {description}
          </p>
        )}

        {isAnswered ? (
          <div
            className={`p-3 rounded-md border ${
              wasGranted
                ? "border-emerald-200 bg-emerald-50/70 dark:border-emerald-800/50 dark:bg-emerald-950/30"
                : "border-rose-200 bg-rose-50/70 dark:border-rose-800/50 dark:bg-rose-950/30"
            }`}
          >
            <div className="flex items-center gap-2">
              <CheckCircle2
                className={`w-4 h-4 ${wasGranted ? "text-green-500" : "text-red-500"}`}
              />
              <span className="font-medium text-sm text-slate-800 dark:text-slate-200">
                {wasGranted
                  ? t(
                      "agent.hitl.status.permission_granted",
                      "Permission granted",
                    )
                  : t(
                      "agent.hitl.status.permission_denied",
                      "Permission denied",
                    )}
              </span>
              <LazyTag color={wasGranted ? "green" : "red"} className="text-xs">
                {wasGranted
                  ? t("agent.hitl.action.allowed", "Allow")
                  : t("agent.hitl.action.denied", "Deny")}
              </LazyTag>
            </div>
          </div>
        ) : (
          <div className="flex items-center justify-between pt-2">
            <label className="flex items-center gap-2 text-sm text-slate-500 dark:text-slate-400 cursor-pointer hover:text-slate-700 dark:hover:text-slate-200 transition-colors">
              <input
                type="checkbox"
                checked={remember}
                onChange={(e) => {
                  setRemember(e.target.checked);
                }}
                className="rounded w-4 h-4 accent-rose-500"
              />
              <span>
                {t("agent.hitl.option.remember_choice", "Remember this choice")}
              </span>
            </label>
            <div className="flex gap-2">
              <LazyButton
                danger
                onClick={() => {
                  onSubmit({ action: "deny", remember });
                }}
                loading={isSubmitting}
                size="middle"
                className="rounded-lg"
              >
                {t("agent.hitl.action.denied", "Deny")}
              </LazyButton>
              <LazyButton
                type="primary"
                onClick={() => {
                  onSubmit({ action: "allow", remember });
                }}
                loading={isSubmitting}
                size="middle"
                className="rounded-lg"
              >
                {t("agent.hitl.action.allowed", "Allow")}
              </LazyButton>
            </div>
          </div>
        )}
      </div>
    );
  },
);
PermissionContent.displayName = "PermissionContent";

// =============================================================================
// Main Component
// =============================================================================

export interface HITLCardActions {
  respondToClarification(id: string, answer: string): Promise<unknown>;
  respondToDecision(id: string, decision: string | string[]): Promise<unknown>;
  respondToEnvVar(id: string, values: Record<string, string>): Promise<unknown>;
  respondToPermission(id: string, granted: boolean): Promise<unknown>;
}

export const InlineHITLCard: React.FC<
  InlineHITLCardProps &
    HITLCardActions & {
      submitting?: boolean;
      requestStatus?: string | undefined;
      onAnswered?: (id: string) => void;
    }
> = memo(
  ({
    hitlType,
    requestId,
    clarificationData,
    decisionData,
    envVarData,
    permissionData,
    isAnswered: isAnsweredProp = false,
    answeredValue: answeredValueProp,
    answeredGranted,
    createdAt,
    expiresAt,
    timeoutSeconds = 300,
    submitting,
    requestStatus,
    onAnswered,
    respondToClarification,
    respondToDecision,
    respondToEnvVar,
    respondToPermission,
  }) => {
    const [localSubmitting, setLocalSubmitting] = useState(false);
    const [localAnsweredValue, setLocalAnsweredValue] = useState<
      string | undefined
    >(undefined);
    const { t } = useTranslation();

    // Check if answered from either props (history) or store (real-time)
    const storeStatus = requestStatus;
    const isAnsweredFromStore =
      storeStatus === "answered" || storeStatus === "completed";
    const isAnswered =
      isAnsweredProp || isAnsweredFromStore || localAnsweredValue !== undefined;

    // Priority: prop from timeline event > local state from submission > fallback
    const answeredValue =
      answeredValueProp ||
      localAnsweredValue ||
      (isAnsweredFromStore
        ? t("agent.hitl.status.submitted", "Submitted")
        : undefined);

    const isCurrentlySubmitting = localSubmitting || Boolean(submitting);

    const handleSubmit = useCallback(
      async (responseData: HITLResponseData) => {
        setLocalSubmitting(true);
        try {
          // Extract the display value before submitting so the card shows it immediately
          let displayValue: string | undefined;

          // Use agentV3 store respond methods which set up WebSocket handler,
          // streaming state, and make the HTTP call in one step.
          switch (hitlType) {
            case "clarification": {
              const data = responseData as ClarificationResponseData;
              const answer = Array.isArray(data.answer)
                ? data.answer.join(", ")
                : data.answer;
              displayValue = answer;
              await respondToClarification(requestId, answer);
              break;
            }
            case "decision": {
              const data = responseData as DecisionResponseData;
              displayValue = Array.isArray(data.decision)
                ? data.decision.join(", ")
                : data.decision;
              await respondToDecision(requestId, data.decision);
              break;
            }
            case "env_var": {
              const data = responseData as EnvVarResponseData;
              displayValue = Object.keys(data.values).join(", ");
              await respondToEnvVar(requestId, data.values);
              break;
            }
            case "permission": {
              const data = responseData as PermissionResponseData;
              displayValue = data.action === "allow" ? "allow" : "deny";
              await respondToPermission(requestId, data.action === "allow");
              break;
            }
          }
          setLocalAnsweredValue(displayValue);
          // Also update unified HITL store status for UI tracking
          onAnswered?.(requestId);
        } catch (error) {
          console.error("Failed to submit HITL response:", error);
          void message.error(
            error instanceof Error
              ? error.message
              : t(
                  "agent.hitl.errors.submitFailed",
                  "Failed to submit response. Please try again.",
                ),
          );
        } finally {
          setLocalSubmitting(false);
        }
      },
      [
        requestId,
        hitlType,
        onAnswered,
        respondToClarification,
        respondToDecision,
        respondToEnvVar,
        respondToPermission,
        t,
      ],
    );

    const handleSubmitAction = useCallback(
      (responseData: HITLResponseData) => {
        void handleSubmit(responseData);
      },
      [handleSubmit],
    );

    const icon = getHITLIcon(hitlType);
    const titleInfo = getHITLTitleKey(hitlType);
    const title = t(titleInfo.key, titleInfo.fallback);
    const color = getHITLColor(hitlType);
    const iconBgClass = getHITLIconBgClass(hitlType);
    const iconColorClass = getHITLIconColorClass(hitlType);
    const bgClass = getHITLBackgroundClass(hitlType);
    const headerBgClass = getHITLHeaderBgClass(hitlType);
    const createdTimeInfo = createdAt ? formatTimeAgoKey(createdAt) : null;

    return (
      <div className="flex items-start gap-3 animate-fade-in-up">
        {/* Avatar - Unified with MessageBubble style */}
        <div
          className={`w-8 h-8 rounded-md border border-slate-200/70 dark:border-slate-800 ${iconBgClass} flex items-center justify-center flex-shrink-0 shadow-sm`}
        >
          <span className={iconColorClass}>{icon}</span>
        </div>

        {/* Card - Unified with ToolExecution/WorkPlan style */}
        <div className="flex-1 max-w-[85%] md:max-w-[75%] lg:max-w-[70%]">
          <div
            className={`${bgClass} border rounded-md overflow-hidden shadow-[0_0_0_1px_rgba(15,23,42,0.03),0_6px_16px_-16px_rgba(15,23,42,0.22)] ${
              !isAnswered
                ? "hover:shadow-[0_0_0_1px_rgba(15,23,42,0.06),0_8px_20px_-18px_rgba(15,23,42,0.28)] transition-[color,background-color,border-color,box-shadow,opacity] duration-200"
                : ""
            }`}
          >
            {/* Header - Unified style */}
            <div
              className={`flex items-center justify-between gap-3 px-3 py-2 border-b ${headerBgClass}`}
            >
              <div
                className="flex min-w-0 items-center gap-2"
                aria-live="polite"
              >
                <span className="text-sm font-semibold text-slate-800 dark:text-slate-200">
                  {title}
                </span>
                {isAnswered ? (
                  <LazyTag
                    color={color}
                    className="text-xs rounded-full opacity-75"
                  >
                    {hitlType === "permission"
                      ? t(
                          "agent.hitl.status.decision_recorded",
                          "Decision recorded",
                        )
                      : t("agent.hitl.status.completed", "Completed")}
                  </LazyTag>
                ) : (
                  <span className="inline-flex items-center gap-1.5">
                    <span
                      className={`h-1.5 w-1.5 rounded-full ${iconColorClass} bg-current`}
                      aria-hidden="true"
                    />
                    <span className="text-xs text-slate-500 dark:text-slate-400">
                      {t("agent.hitl.status.pending", "Pending")}
                    </span>
                  </span>
                )}
              </div>
              {isAnswered ? (
                createdTimeInfo ? (
                  <span className="shrink-0 text-xs text-content-tertiary">
                    {t(
                      createdTimeInfo.key,
                      createdTimeInfo.fallback,
                      createdTimeInfo.params ?? {},
                    )}
                  </span>
                ) : null
              ) : hitlType === "permission" ? (
                // Permission asks wait for the user without an expiry countdown.
                <span className="shrink-0 text-xs text-slate-500 dark:text-slate-400">
                  {t(
                    "agent.hitl.permission.awaiting",
                    "Awaiting your decision",
                  )}
                </span>
              ) : (
                <CountdownTimer
                  expiresAt={expiresAt}
                  timeoutSeconds={timeoutSeconds}
                  color={color}
                />
              )}
            </div>

            {/* Content */}
            <div className="p-3 bg-white dark:bg-slate-950">
              {hitlType === "clarification" && clarificationData && (
                <ClarificationContent
                  data={clarificationData}
                  onSubmit={handleSubmitAction}
                  isSubmitting={isCurrentlySubmitting}
                  isAnswered={isAnswered}
                  answeredValue={answeredValue}
                />
              )}
              {hitlType === "decision" && decisionData && (
                <DecisionContent
                  data={decisionData}
                  onSubmit={handleSubmitAction}
                  isSubmitting={isCurrentlySubmitting}
                  isAnswered={isAnswered}
                  answeredValue={answeredValue}
                />
              )}
              {hitlType === "env_var" && envVarData && (
                <EnvVarContent
                  data={envVarData}
                  onSubmit={handleSubmitAction}
                  isSubmitting={isCurrentlySubmitting}
                  isAnswered={isAnswered}
                />
              )}
              {hitlType === "permission" && permissionData && (
                <PermissionContent
                  data={permissionData}
                  onSubmit={handleSubmitAction}
                  isSubmitting={isCurrentlySubmitting}
                  isAnswered={isAnswered}
                  answeredValue={answeredValue}
                  answeredGranted={
                    answeredGranted ??
                    (answeredValue === "allow" || answeredValue === "Granted")
                  }
                />
              )}
            </div>
          </div>
        </div>
      </div>
    );
  },
);
InlineHITLCard.displayName = "InlineHITLCard";

export default InlineHITLCard;
