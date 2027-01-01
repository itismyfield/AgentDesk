import { Component, type ErrorInfo, type ReactNode } from "react";
import { Button } from "../../kit/free/button-clean";
import { KitCard } from "./KitPrimitives";
import { retryFailedRoutes } from "../../app/staleChunkReload";

interface CardBoundaryProps {
  name: string;
  onRetry?: () => void;
  resetKey?: unknown;
  isKo: boolean;
  className?: string;
  children: ReactNode;
}

export class CardBoundary extends Component<CardBoundaryProps, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error(`CardBoundary(${this.props.name}):`, error, info);
  }

  componentDidUpdate(previous: CardBoundaryProps, { failed }: { failed: boolean }) {
    if (failed && previous.resetKey !== this.props.resetKey) this.setState({ failed: false });
  }

  private retry = () => {
    this.props.onRetry?.();
    this.setState({ failed: false }, retryFailedRoutes());
  };

  render() {
    if (!this.state.failed) return this.props.children;
    const { isKo, name, className } = this.props;
    return (
      <KitCard pad="md" role="alert" data-testid="card-boundary" className={className}>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <span className="text-[13.5px] text-[var(--fg-dim)]">{isKo ? `${name}을(를) 표시하지 못했어요.` : `Could not show ${name}.`}</span>
          <Button variant="secondary" size="sm" onClick={this.retry}>{isKo ? "다시 시도" : "Try again"}</Button>
        </div>
      </KitCard>
    );
  }
}
