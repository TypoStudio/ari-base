// The package's icons: one lucide glyph per meaning, for `<Icon icon={…} />` and the `startIcon` /
// `icon` slots. Lucide is the set the neutral theme draws its own icons from, so these match the
// theme's chevrons, close and status glyphs. A meaning the theme already names (`close`, `error`,
// `warning`, `chevronRight`, `arrowDown`, `stop`) is used by that name instead.
export {
  // What a conversation runs on
  Bot as BotIcon, // an AI agent (runner, account)
  Sparkles as SparkIcon, // a model
  Brain as EffortIcon, // thinking: the effort picker and the thinking row
  Shield as ShieldIcon, // permissions: the mode picker and an approval request
  MessageCircleQuestion as QuestionIcon, // the agent asks
  Ban as DeniedIcon, // a denied tool
  // Things
  Folder as FolderIcon,
  FolderOpen as FolderOpenIcon, // choosing a folder
  Folders as FoldersIcon, // the work folder list
  File as FileIcon,
  FileText as DocumentIcon, // a document the agent wrote (an artifact)
  MessageSquare as ChatIcon, // the conversation role
  MessagesSquare as ConversationsIcon,
  Hammer as WorkIcon, // the work role
  LayoutTemplate as ScreenIcon, // the screen-generation role
  SquareTerminal as TerminalIcon, // a CLI agent, a command run
  Blocks as AppToolsIcon, // the app's tools (MCP)
  Wrench as ToolIcon, // any other tool
  Pencil as EditIcon, // a tool that edits
  Eye as ReadIcon, // a tool that reads
  SlidersHorizontal as DefaultsIcon, // defaults by role
  Timer as SessionIcon, // session defaults
  Radar as DetectIcon, // agents found on this computer
  // Billing
  Repeat as SubscriptionIcon,
  Coins as MeteredIcon, // pay as you go, and its prices
  HardDrive as LocalIcon,
  // Actions
  Plus as PlusIcon, // add, new, attach
  Trash2 as TrashIcon, // remove, delete
  RefreshCw as RefreshIcon, // refresh, probe, reconnect
  PlugZap as TestIcon, // test a connection
  Variable as EnvIcon, // environment variables
  LogIn as SignInIcon,
  Play as ResumeIcon,
  Reply as AnswerIcon,
  History as OlderIcon, // load older history
  Check as AllowIcon,
  Copy as CopyIcon, // copy a message
  CheckCheck as AlwaysIcon,
  X as RejectIcon,
  Send as SendIcon,
  FoldVertical as CompactIcon,
  Power as PowerIcon, // end a session
  Maximize2 as MaximizeIcon,
  Minimize2 as RestoreIcon,
} from 'lucide-react'

