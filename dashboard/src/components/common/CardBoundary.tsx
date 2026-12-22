import { Component, type ErrorInfo, type ReactNode } from "react";
import { Button } from "../../kit/free/button-clean";
import { KitCard } from "./KitPrimitives";

interface CardBoundaryProps {
  name: string;
  isKo: boolean;
  className?: string;
  children: ReactNode;
}

/** Keeps one broken card from taking the page down: the rest keeps working and this one offers a retry. */
export class CardBoundary extends Component<CardBoundaryProps, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error(`CardBoundary(${this.props.name}):`, error, info);
  }

  render() {
    if (!this.state.failed) return this.props.children;
    const { isKo, name, className } = this.props;
    return (
      <KitCard pad="md" role="alert" data-testid="card-boundary" className={className}>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <span className="text-[13.5px] text-[var(--fg-dim)]">{isKo ? `${name}을(를) 표시하지 못했어요.` : `Could not show ${name}.`}</span>
          <Button variant="secondary" size="sm" onClick={() => this.setState({ failed: false })}>{isKo ? "다시 시도" : "Try again"}</Button>
        </div>
      </KitCard>
    );
  }
}
