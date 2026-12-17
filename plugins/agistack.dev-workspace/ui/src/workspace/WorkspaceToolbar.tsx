import { useEffect, useRef, useState } from 'react';
import { Check, FolderOpen, FolderPlus, Search, SlidersHorizontal, SquarePen, X } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';

interface WorkspaceToolbarProps {
  query: string;
  onSearch: (value: string) => void;
  archived: boolean;
  onArchived: (value: boolean) => void;
  groupMode: 'workspace' | 'flat';
  onGroupMode: (value: 'workspace' | 'flat') => void;
  onNewSession: () => void;
  onAdd: () => void;
  onBrowse?: () => void;
}

export function WorkspaceToolbar({
  query, onSearch, archived, onArchived, groupMode, onGroupMode, onNewSession, onAdd, onBrowse,
}: WorkspaceToolbarProps) {
  const { t } = useI18n();
  const [searching, setSearching] = useState(false);
  const [filters, setFilters] = useState(false);
  const searchButton = useRef<HTMLButtonElement>(null);
  const filterButton = useRef<HTMLButtonElement>(null);
  const filterPanel = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!filters) return;
    const dismiss = (event: Event) => {
      if (!filterPanel.current?.contains(event.target as Node)) setFilters(false);
    };
    document.addEventListener('pointerdown', dismiss);
    document.addEventListener('focusin', dismiss);
    return () => {
      document.removeEventListener('pointerdown', dismiss);
      document.removeEventListener('focusin', dismiss);
    };
  }, [filters]);

  const closeSearch = () => {
    setSearching(false);
    onSearch('');
    searchButton.current?.focus();
  };

  const closeFilters = () => {
    setFilters(false);
    filterButton.current?.focus();
  };

  const option = (label: string, checked: boolean, select: () => void) => (
    <button type="button" aria-pressed={checked} onClick={() => { select(); closeFilters(); }}>
      {label}
      {checked && <Check size={14} />}
    </button>
  );

  return (
    <>
      <button type="button" className="ws-new-session" data-testid="ws-new-session" onClick={onNewSession}>
        <SquarePen size={16} />{t('shell.newSession')}
      </button>
      <div className="ws-sidebar-header">
        <span className="ws-sidebar-label">{t('workspace.title')}</span>
        <button type="button" className="ws-icon" ref={searchButton} data-testid="ws-search"
          aria-label={t('workspace.search')} title={t('workspace.search')} aria-expanded={searching}
          onClick={() => searching ? closeSearch() : setSearching(true)}>
          <Search size={16} />
        </button>
        <div ref={filterPanel} onKeyDown={e => {
          if (e.key === 'Escape' && filters) {
            e.preventDefault();
            e.stopPropagation();
            closeFilters();
          }
        }}>
          <button type="button" ref={filterButton} className="ws-icon" data-testid="ws-filters"
            aria-label={t('workspace.filters')} title={t('workspace.filters')} aria-expanded={filters}
            data-filtered={archived || groupMode === 'flat'} onClick={() => setFilters(!filters)}>
            <SlidersHorizontal size={16} />
          </button>
          {filters && (
            <div className="ws-filter-panel" role="group" aria-label={t('workspace.filters')}>
              {option(t('workspace.filterAll'), !archived, () => onArchived(false))}
              {option(t('workspace.filterArchived'), archived, () => onArchived(true))}
              <hr />
              {option(t('workspace.groupByWorkspace'), groupMode === 'workspace', () => onGroupMode('workspace'))}
              {option(t('workspace.groupFlat'), groupMode === 'flat', () => onGroupMode('flat'))}
              {onBrowse && <>
                <hr />
                <button type="button" data-testid="ws-browse-workspace" onClick={() => { closeFilters(); onBrowse(); }}>
                  {t('workspace.browseWorkspace')}<FolderOpen size={15} />
                </button>
              </>}
            </div>
          )}
        </div>
        <button type="button" className="ws-icon" data-testid="add-workspace-btn"
          aria-label={t('workspace.modalTitle')} title={t('workspace.modalTitle')} onClick={onAdd}>
          <FolderPlus size={17} />
        </button>
      </div>
      {searching && (
        <div className="ws-search-box">
          <Search size={14} />
          <input type="search" autoFocus aria-label={t('workspace.search')}
            placeholder={t('shell.searchPlaceholder')} value={query}
            onChange={event => onSearch(event.currentTarget.value)}
            onKeyDown={event => {
              if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                closeSearch();
              }
            }} />
          <button type="button" className="ws-icon" aria-label={t('common.close')} onClick={closeSearch}>
            <X size={14} />
          </button>
        </div>
      )}
    </>
  );
}
